// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Who is editing a notebook (T1 section 8). One row a file: its holder, and the person taking over from them.
//!
//! The rules are the pure functions of [`Presence`]. Each time the row goes to somebody its generation goes up by
//! one, and the file's open write handles of older generations are voided in the same transaction: a person who was
//! replaced cannot save with what they still hold.

use jiff::Timestamp;
use krishiv_platform_api::{Caller, store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, FileId, PlatformId};
use uuid::Uuid;

use crate::common::{Notebooks, principal, sql};
use crate::shapes::NotebookPresence;

/// How long a holder stays without renewing.
const LAPSE: i64 = 120 * 1_000_000;
/// How long a take over waits for a save to begin.
const BEGIN_SAVE: i64 = 10 * 1_000_000;
/// The longest a take over waits for a save that began.
const LAST_SAVE: i64 = 15 * 1_000_000;

/// The person editing. Times are microseconds since 1970.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Holder {
    /// The person.
    pub id: Uuid,
    /// Since when they are editing.
    pub since: i64,
    /// When they last renewed.
    pub renewed_at: i64,
}

/// A take over that has not ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakeOver {
    /// Who takes over.
    pub taker: Uuid,
    /// When they asked.
    pub at: i64,
    /// The write handle the holder got after that, for their last save.
    pub save: Option<Uuid>,
}

/// One file's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Presence {
    /// Goes up each time the row goes to somebody.
    pub generation: i64,
    /// Who is editing.
    pub holder: Option<Holder>,
    /// Who takes over; only while there is a holder.
    pub over: Option<TakeOver>,
}

/// The answer to a person who asks to edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// They hold the row.
    Editing,
    /// They are taking over; this person may still save once.
    HandingOver(Uuid),
    /// This person holds the row, or takes it over.
    Busy(Uuid),
}

impl Presence {
    /// Gives the row to `person` from `at` on.
    fn give(&mut self, person: Uuid, at: i64) {
        self.generation += 1;
        self.holder = Some(Holder {
            id: person,
            since: at,
            renewed_at: at,
        });
        self.over = None;
    }

    /// The row as it stands at `now`: a take over that is due has happened, and a holder who stopped renewing is
    /// gone. `save_open` says whether the take over's write handle is still open.
    pub fn settle(&mut self, now: i64, save_open: bool) {
        if let Some(over) = self.over {
            let limit = over.at + LAST_SAVE;
            let due = match (over.save, save_open) {
                (None, _) => over.at + BEGIN_SAVE,
                (Some(_), true) => limit,
                (Some(_), false) => limit.min(now),
            };
            if due > now {
                return;
            }
            self.give(over.taker, due);
        }
        if self.holder.is_some_and(|h| h.renewed_at + LAPSE < now) {
            self.holder = None;
        }
    }

    /// `me` asks to edit at `now`. The row has been settled.
    pub fn ask(&mut self, me: Uuid, now: i64, take_over: bool) -> Asked {
        let Some(holder) = &mut self.holder else {
            self.give(me, now);
            return Asked::Editing;
        };
        match self.over {
            Some(over) if over.taker == me => Asked::HandingOver(holder.id),
            Some(over) => Asked::Busy(over.taker),
            None if holder.id == me => {
                holder.renewed_at = now;
                Asked::Editing
            }
            None if take_over => {
                self.over = Some(TakeOver {
                    taker: me,
                    at: now,
                    save: None,
                });
                Asked::HandingOver(holder.id)
            }
            None => Asked::Busy(holder.id),
        }
    }

    /// `me` stops editing, or stops taking over, at `now`. The row has been settled.
    pub fn release(&mut self, me: Uuid, now: i64) {
        if let Some(over) = self.over {
            if over.taker == me {
                self.over = None;
            } else if self.holder.is_some_and(|h| h.id == me) {
                self.give(over.taker, now);
            }
        } else if self.holder.is_some_and(|h| h.id == me) {
            // A new generation, so that a save handle still out saves nothing.
            self.generation += 1;
            self.holder = None;
        }
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    generation: i64,
    holder_id: Option<Uuid>,
    since: Option<i64>,
    renewed_at: Option<i64>,
    taker_id: Option<Uuid>,
    taken_over_at: Option<i64>,
    last_save_handle_id: Option<Uuid>,
}

impl Row {
    fn presence(self) -> Presence {
        let holder = match (self.holder_id, self.since, self.renewed_at) {
            (Some(id), Some(since), Some(renewed_at)) => Some(Holder {
                id,
                since,
                renewed_at,
            }),
            _ => None,
        };
        Presence {
            generation: self.generation,
            holder,
            over: self
                .taker_id
                .zip(self.taken_over_at)
                .map(|(taker, at)| TakeOver {
                    taker,
                    at,
                    save: self.last_save_handle_id,
                }),
        }
    }
}

macro_rules! presence_row {
    ($end:literal) => {
        concat!(
            "SELECT generation, holder_id, (extract(epoch FROM since) * 1000000)::bigint AS since, ",
            "(extract(epoch FROM renewed_at) * 1000000)::bigint AS renewed_at, taker_id, ",
            "(extract(epoch FROM taken_over_at) * 1000000)::bigint AS taken_over_at, last_save_handle_id ",
            "FROM notebook_presence WHERE file_id = $1",
            $end
        )
    };
}

/// A row that this transaction holds, as it was and as it is to be.
pub(crate) struct Held {
    file: Uuid,
    stored: Presence,
    pub(crate) now: Presence,
}

impl Notebooks {
    /// Locks the file's row, makes it if there is none, and settles it.
    pub(crate) async fn hold_presence(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        workspace: Uuid,
        file: Uuid,
        now: Timestamp,
    ) -> Result<Held, ApiError> {
        self.hold_presence_without(tx, caller, workspace, file, None, now)
            .await
    }

    /// [`Notebooks::hold_presence`], where `unsent` is a take over's save handle that got no URL: it is taken off
    /// the row before the row is settled, since its end would otherwise count as a save that is done.
    pub(crate) async fn hold_presence_without(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        workspace: Uuid,
        file: Uuid,
        unsent: Option<Uuid>,
        now: Timestamp,
    ) -> Result<Held, ApiError> {
        sqlx::query(
            "INSERT INTO notebook_presence (org_id, workspace_id, file_id) VALUES ($1, $2, $3) \
             ON CONFLICT DO NOTHING",
        )
        .bind(caller.org_id)
        .bind(workspace)
        .bind(file)
        .execute(&mut **tx)
        .await
        .map_err(sql)?;
        let row: Row = sqlx::query_as(presence_row!(" FOR UPDATE"))
            .bind(file)
            .fetch_one(&mut **tx)
            .await
            .map_err(sql)?;
        let stored = row.presence();
        let mut row = stored;
        if let Some(over) = &mut row.over
            && over.save.is_some()
            && over.save == unsent
        {
            over.save = None;
        }
        Ok(Held {
            file,
            stored,
            now: self.settled(tx, row, now).await?,
        })
    }

    /// Stores the row if it changed, and voids the older generations' write handles if it went to somebody.
    pub(crate) async fn keep_presence(
        &self,
        tx: &mut TenantTx,
        held: &Held,
    ) -> Result<(), ApiError> {
        let Held { file, stored, now } = held;
        if stored == now {
            return Ok(());
        }
        sqlx::query(
            "UPDATE notebook_presence SET generation = $2, holder_id = $3, \
             since = to_timestamp($4::bigint / 1000000.0), \
             renewed_at = to_timestamp($5::bigint / 1000000.0), \
             state = CASE WHEN $6::uuid IS NULL THEN 'editing' ELSE 'handing_over' END, \
             taker_id = $6, taken_over_at = to_timestamp($7::bigint / 1000000.0), \
             last_save_handle_id = $8 WHERE file_id = $1",
        )
        .bind(file)
        .bind(now.generation)
        .bind(now.holder.map(|h| h.id))
        .bind(now.holder.map(|h| h.since))
        .bind(now.holder.map(|h| h.renewed_at))
        .bind(now.over.map(|o| o.taker))
        .bind(now.over.map(|o| o.at))
        .bind(now.over.and_then(|o| o.save))
        .execute(&mut **tx)
        .await
        .map_err(sql)?;
        if now.generation > stored.generation {
            self.files.void_saves(tx, *file, now.generation).await?;
        }
        Ok(())
    }

    async fn settled(
        &self,
        tx: &mut TenantTx,
        mut row: Presence,
        now: Timestamp,
    ) -> Result<Presence, ApiError> {
        let save_open = match row.over.and_then(|over| over.save) {
            Some(handle) => self.files.save_open(tx, handle, now).await?,
            None => false,
        };
        row.settle(now.as_microsecond(), save_open);
        Ok(row)
    }

    pub(crate) async fn read_presence(
        &self,
        caller: &Caller,
        workspace: Uuid,
        file: Uuid,
    ) -> Result<NotebookPresence, ApiError> {
        let now = self.clock.now();
        let mut tx = self.tx(caller, workspace).await?;
        self.file(&mut tx, caller, workspace, file).await?;
        let row: Option<Row> = sqlx::query_as(presence_row!(""))
            .bind(file)
            .fetch_optional(&mut *tx)
            .await
            .map_err(sql)?;
        let row = row.map(Row::presence).unwrap_or_default();
        let holder = self.settled(&mut tx, row, now).await?.holder;
        Ok(NotebookPresence {
            file_id: FileId::from_uuid(file).to_string(),
            holder: match holder {
                Some(holder) => Some(principal(&mut tx, holder.id).await.map_err(sql)?.person()),
                None => None,
            },
            since: holder.map(|h| time_text(h.since)).transpose()?,
        })
    }

    /// Needs no right to the file: a person who lost it still gives up their own row, and learns nothing.
    pub(crate) async fn release_presence(
        &self,
        caller: &Caller,
        workspace: Uuid,
        file: Uuid,
    ) -> Result<(), ApiError> {
        let now = self.clock.now();
        let mut tx = self.tx(caller, workspace).await?;
        let row: Option<Row> = sqlx::query_as(presence_row!(" FOR UPDATE"))
            .bind(file)
            .fetch_optional(&mut *tx)
            .await
            .map_err(sql)?;
        let Some(stored) = row.map(Row::presence) else {
            return Ok(());
        };
        let mut held = Held {
            file,
            stored,
            now: self.settled(&mut tx, stored, now).await?,
        };
        held.now.release(caller.principal_id, now.as_microsecond());
        self.keep_presence(&mut tx, &held).await?;
        tx.commit().await.map_err(store_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000;
    const ANN: Uuid = Uuid::from_u128(1);
    const BOB: Uuid = Uuid::from_u128(2);
    const CAT: Uuid = Uuid::from_u128(3);
    const SAVE: Uuid = Uuid::from_u128(9);

    /// Ann edits since 0.
    fn ann() -> Presence {
        let mut row = Presence::default();
        assert_eq!(row.ask(ANN, 0, false), Asked::Editing);
        row
    }

    fn holder(row: &Presence) -> Option<Uuid> {
        row.holder.map(|h| h.id)
    }

    #[test]
    fn the_first_to_ask_edits_and_renewing_keeps_the_generation() {
        let mut row = ann();
        assert_eq!((holder(&row), row.generation), (Some(ANN), 1));
        assert_eq!(row.ask(ANN, 45 * S, true), Asked::Editing);
        assert_eq!(row.generation, 1);
        assert_eq!(row.ask(BOB, 46 * S, false), Asked::Busy(ANN));
        row.settle(165 * S, false);
        assert_eq!(holder(&row), Some(ANN));
        row.settle(165 * S + 1, false);
        assert_eq!((holder(&row), row.generation), (None, 1));
    }

    #[test]
    fn taking_the_row_again_after_a_lapse_is_a_new_generation() {
        for next in [ANN, BOB] {
            let mut row = ann();
            row.settle(121 * S, false);
            assert_eq!(row.ask(next, 121 * S, false), Asked::Editing);
            assert_eq!((holder(&row), row.generation), (Some(next), 2));
        }
    }

    #[test]
    fn a_take_over_waits_ten_seconds_for_a_save_to_begin() {
        let mut row = ann();
        assert_eq!(row.ask(BOB, 5 * S, true), Asked::HandingOver(ANN));
        row.settle(15 * S - 1, false);
        assert_eq!(row.ask(BOB, 15 * S - 1, false), Asked::HandingOver(ANN));
        assert_eq!(row.ask(ANN, 15 * S - 1, true), Asked::Busy(BOB));
        assert_eq!(row.ask(CAT, 15 * S - 1, true), Asked::Busy(BOB));
        row.settle(15 * S, false);
        assert_eq!((holder(&row), row.generation), (Some(BOB), 2));
        assert_eq!(row.holder.map(|h| h.since), Some(15 * S));
        assert_eq!(row.over, None);
        assert_eq!(row.ask(ANN, 16 * S, false), Asked::Busy(BOB));
    }

    #[test]
    fn a_take_over_ends_with_the_last_save_or_at_fifteen_seconds() {
        let mut row = ann();
        row.ask(BOB, 0, true);
        row.over = row.over.map(|o| TakeOver {
            save: Some(SAVE),
            ..o
        });
        row.settle(14 * S, true);
        assert_eq!(holder(&row), Some(ANN));
        let mut saved = row;
        saved.settle(3 * S, false);
        assert_eq!(saved.holder.map(|h| (h.id, h.since)), Some((BOB, 3 * S)));
        row.settle(15 * S, true);
        assert_eq!(holder(&row), Some(BOB));
    }

    #[test]
    fn a_taker_who_never_came_back_lapses_too() {
        let mut row = ann();
        row.ask(BOB, 0, true);
        row.settle(1_000 * S, false);
        assert_eq!((row.holder, row.over, row.generation), (None, None, 2));
    }

    #[test]
    fn releasing() {
        let mut row = ann();
        row.release(BOB, S);
        assert_eq!(row, ann());
        row.release(ANN, S);
        assert_eq!((row.holder, row.generation), (None, 2));

        let mut given = ann();
        given.ask(BOB, 0, true);
        let mut kept = given;
        given.release(CAT, S);
        assert_eq!(given, kept);
        given.release(ANN, S);
        assert_eq!((holder(&given), given.generation), (Some(BOB), 2));
        kept.release(BOB, S);
        assert_eq!(kept, ann());
    }
}
