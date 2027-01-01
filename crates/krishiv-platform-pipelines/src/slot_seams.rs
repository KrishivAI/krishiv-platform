// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a pipeline that reads a database's changes needs from others: the record of its replication slots, and what
//! the engine is told and tells about its streams.

use krishiv_platform_store::TenantTx;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::seams::{SeamFuture, Subject};

/// A table whose changes a flow reads (`read_cdc`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChangeRead {
    /// The name of the connection it is read through.
    pub connection: String,
    /// The table in the source, as `schema.table`.
    pub object: String,
    /// What the flow takes: `snapshot_then_changes`, or `changes` without a first copy.
    pub mode: String,
    /// The publication that the source's owner made; absent where Krishiv makes and keeps one.
    #[serde(default)]
    pub publication: Option<String>,
}

/// What is known of a source before a slot is made on it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceFacts {
    /// The server of the connection, as `host:port`.
    pub server: String,
    /// The database of the connection.
    pub database: String,
    /// How much log the source keeps for a slot; absent where it is not known or has no bound.
    pub wal_limit_bytes: Option<i64>,
    /// Another pipeline that has a slot on this source.
    pub read_by: Option<Uuid>,
}

/// A slot as the plan wants it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WantedSlot {
    /// The connection to the source.
    pub connection_id: Uuid,
    /// Its name on the source.
    pub slot_name: String,
    /// The publication it reads.
    pub publication: String,
    /// Whether Krishiv makes, changes and drops the publication.
    pub managed: bool,
    /// The server it is on, as `host:port`.
    pub server: String,
    /// The database it is in.
    pub database: String,
    /// The tables that are read through it, as `schema.table`.
    pub tables: Vec<String>,
    /// How much log the source keeps for it.
    pub wal_limit_bytes: Option<i64>,
}

/// Where a slot is in its life, as far as a pipeline cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotStanding {
    /// It may be used, or made.
    Usable,
    /// The source dropped the log that it needs.
    Lost,
    /// It is being dropped.
    Dropping,
    /// It could not be dropped, and someone must look at it.
    Orphaned,
}

/// A slot that a pipeline has on a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldSlot {
    /// Its row.
    pub id: Uuid,
    /// The connection to the source.
    pub connection_id: Uuid,
    /// Its name on the source.
    pub slot_name: String,
    /// The publication it reads.
    pub publication: String,
    /// Whether Krishiv makes, changes and drops the publication.
    pub managed: bool,
    /// The server it is on, as `host:port`.
    pub server: String,
    /// The database it is in.
    pub database: String,
    /// Where it is in its life.
    pub standing: SlotStanding,
    /// Whether a run may have made a part of it. Otherwise nothing of it is on the source.
    pub begun: bool,
    /// The log that the source keeps for it, in bytes, when it was last read.
    pub retained_wal_bytes: Option<i64>,
    /// The log that the source can still write before the slot is lost, in bytes.
    pub safe_wal_size: Option<i64>,
    /// How fast the source writes its log, in bytes a second.
    pub wal_rate: Option<i64>,
}

/// What a run may do about a slot on the source. The words are the engine's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotPermission {
    /// Use the slot that is there. Make nothing.
    Existing,
    /// Make it: a person confirmed it, and no run tried before.
    CreateConfirmed,
    /// Go on making it: an earlier run began to, and may have made a part.
    ResumeCreation,
}

/// The record of the slots that pipelines have on the databases of customers.
///
/// Every method works in the caller's transaction and never reaches a source itself: what has to happen there is
/// recorded and done by others.
pub trait Slots: Send + Sync + 'static {
    /// What is known of the source behind `connection`, for the plan of `subject`.
    fn facts<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        connection: Uuid,
    ) -> SeamFuture<'a, SourceFacts>;

    /// The slots of `subject`, locked until `tx` ends.
    fn of_pipeline<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
    ) -> SeamFuture<'a, Vec<HeldSlot>>;

    /// Records a slot that `by` confirmed, before anything makes it. A slot that is there gets the tables of `wanted`.
    /// Refused while one with that name is being dropped or is orphaned, and when another pipeline reads the source.
    fn reserve<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        wanted: &'a WantedSlot,
        by: Uuid,
    ) -> SeamFuture<'a, Uuid>;

    /// Begins to drop the slot `id`, which `by` confirmed. Nothing happens to one that is being dropped.
    fn begin_drop<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        id: Uuid,
        by: Uuid,
    ) -> SeamFuture<'a, ()>;

    /// What a run that starts now may do about the slot `id`. It is recorded in `tx`, which must be committed before
    /// the run is asked for.
    fn starting<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        id: Uuid,
    ) -> SeamFuture<'a, SlotPermission>;

    /// Takes what a run reports about a slot.
    fn reported<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        report: &'a SlotReport,
    ) -> SeamFuture<'a, ()>;

    /// Records whether a run reads the slots of `subject` now.
    fn reading<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        running: bool,
    ) -> SeamFuture<'a, ()>;
}

/// A slot in the start of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotStart {
    /// Its row. The engine writes it into its own record of the slot and reports under it.
    pub slot_id: Uuid,
    /// The connection to the source.
    pub connection_id: Uuid,
    /// The connection's name, as the flows have it.
    pub connection: String,
    /// The slot's name on the source.
    pub slot_name: String,
    /// The publication it reads.
    pub publication: String,
    /// Whether the engine makes and changes the publication.
    pub managed: bool,
    /// What the engine may do on the source.
    pub permission: SlotPermission,
    /// The streams to read. A flow whose stream is not here is left out of the run, and stops no other.
    pub streams: Vec<StreamStart>,
    /// The streams to take out of the slot's record and then out of a managed publication, before the slot confirms
    /// more of the log.
    pub leave: Vec<StreamStart>,
}

/// A stream in the start of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamStart {
    /// Its row.
    pub stream_id: Uuid,
    /// The table in the source, as `schema.table`.
    pub object: String,
    /// The dataset it writes.
    pub target: String,
    /// The sync again that the run has to do first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resync: Option<ResyncStart>,
}

/// A confirmed sync again in the start of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResyncStart {
    /// The request.
    pub request_id: Uuid,
    /// The tag that keeps the target's old rows.
    pub tag: String,
}

/// What a run says about a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotReport {
    /// The slot's row.
    pub slot_id: Uuid,
    /// What happened.
    pub event: SlotEvent,
}

/// What happened to a slot in a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotEvent {
    /// It is there and the run reads it.
    Made {
        /// The server it is on.
        system_identifier: String,
        /// Whether an earlier run had begun to make it.
        resumed: bool,
    },
    /// An object of that name was there, which is not ours. Nothing was made.
    Refused,
}

/// What a run says about a stream. Each field that is absent was not reported, and keeps what the record has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamReport {
    /// The stream's row.
    pub stream_id: Uuid,
    /// Where it is.
    pub phase: Option<StreamPhase>,
    /// The position it has taken in, as the source writes it. For display only.
    pub position: Option<String>,
    /// When its newest change was committed in the target, in microseconds since 1970.
    pub committed_us: Option<i64>,
    /// How old the newest change is that it has taken in.
    pub lag_seconds: Option<i64>,
    /// How much log it has still to take in.
    pub lag_bytes: Option<i64>,
    /// The rows of the first copy that are in the target.
    pub rows_copied: Option<i64>,
    /// The rows that the first copy will have, as the source estimates them.
    pub rows_total: Option<i64>,
    /// Why it stopped.
    pub error: Option<StreamError>,
    /// It is out of the slot's record.
    pub detached: bool,
    /// It is out of the publication, or the publication is not ours to change.
    pub unpublished: bool,
    /// The sync again that is finished with this report.
    pub resynced: Option<Uuid>,
}

/// Where a stream is in a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamPhase {
    /// It copies the rows that were there.
    Snapshotting,
    /// It follows the changes.
    Streaming,
    /// It follows them, with trouble that it retries.
    Degraded,
    /// It stopped. Others go on.
    Failed,
}

/// Why a stream stopped. Never the source's own message, which can quote a row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamError {
    /// The error class.
    pub class: String,
    /// The source's SQLSTATE.
    pub sqlstate: Option<String>,
    /// The constraint it concerns.
    pub constraint: Option<String>,
    /// The table it concerns.
    pub table: Option<String>,
}
