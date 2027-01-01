// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The replication slots in the life of a pipeline: what a deploy would make and drop on a customer's database, and
//! the confirmations that a deploy, a pause and a deletion need before they touch one.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use krishiv_platform_api::time_text;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ConnectionId, ErrorCode, PipelineId, PlatformId as _};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::checks::{bad_field, internal};
use crate::pipelines::Pipelines;
use crate::plan::{FLOW_UNSUPPORTED, Planned};
use crate::runs::{NOT_DEPLOYED, live_plan};
use crate::seams::{DatasetClass, DryRun, Source, Subject};
use crate::slot_seams::{HeldSlot, SlotStanding, Slots, WantedSlot};

/// The class of a change to a source's replication slot that nobody confirmed.
pub const CONFIRMATION_REQUIRED: &str = "KRISHIV_CDC_CONFIRMATION_REQUIRED";
/// The class of a pipeline on a source that another pipeline reads the changes of.
pub const SOURCE_ALREADY_READ: &str = "KRISHIV_INGEST_SOURCE_ALREADY_READ";
/// The class of a slot that could not be dropped yet.
pub const SLOT_ORPHANED: &str = "KRISHIV_CDC_SLOT_ORPHANED";
/// The class of a slot whose log the source dropped.
pub const SLOT_LOST: &str = "KRISHIV_CDC_SLOT_LOST";

/// The most tables that one pipeline may read the changes of.
pub const MAX_STREAMS: usize = 500;

/// What a deploy does with a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlotAction {
    /// Makes it, and its publication where Krishiv manages that.
    Create,
    /// Drops it, and the publication that Krishiv made.
    Drop,
}

/// Who keeps a publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicationMode {
    /// The source's owner made it, and Krishiv never changes it.
    Provided,
    /// Krishiv makes, changes and drops it.
    Managed,
}

/// What a deploy would do on a source's database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PlannedSlot {
    /// What it does.
    pub action: SlotAction,
    /// The connection to the source.
    pub connection_id: String,
    /// The slot's name on the source.
    pub slot_name: String,
    /// The publication it reads.
    pub publication: String,
    /// Who keeps the publication.
    pub publication_mode: PublicationMode,
    /// The server it is on, as `host:port`.
    pub server: String,
    /// The database it is in.
    pub database: String,
    /// The tables that are read through it, as `schema.table`.
    pub tables: Vec<String>,
    /// How much log the source keeps for the slot, in bytes; `null` where it is not known or has no bound.
    pub wal_limit_bytes: Option<i64>,
}

/// The yes of a person to one [`PlannedSlot`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SlotConfirmation {
    /// What the plan does.
    pub action: SlotAction,
    /// The connection to the source.
    pub connection_id: String,
    /// The slot's name, as the plan has it.
    pub slot_name: String,
    /// The publication's name, as the plan has it.
    pub publication: String,
    /// The server that the slot is on, as the plan has it.
    pub server: String,
    /// The database that the slot is in, as the plan has it.
    pub database: String,
}

impl SlotConfirmation {
    fn is_for(&self, planned: &PlannedSlot) -> bool {
        self.action == planned.action
            && self.connection_id == planned.connection_id
            && self.slot_name == planned.slot_name
            && self.publication == planned.publication
            && self.server == planned.server
            && self.database == planned.database
    }
}

impl PlannedSlot {
    pub(crate) fn create(wanted: &WantedSlot) -> Self {
        Self {
            action: SlotAction::Create,
            connection_id: ConnectionId::from_uuid(wanted.connection_id).to_string(),
            slot_name: wanted.slot_name.clone(),
            publication: wanted.publication.clone(),
            publication_mode: mode_of(wanted.managed),
            server: wanted.server.clone(),
            database: wanted.database.clone(),
            tables: wanted.tables.clone(),
            wal_limit_bytes: wanted.wal_limit_bytes,
        }
    }

    pub(crate) fn drop_of(slot: &HeldSlot) -> Self {
        Self {
            action: SlotAction::Drop,
            connection_id: ConnectionId::from_uuid(slot.connection_id).to_string(),
            slot_name: slot.slot_name.clone(),
            publication: slot.publication.clone(),
            publication_mode: mode_of(slot.managed),
            server: slot.server.clone(),
            database: slot.database.clone(),
            tables: Vec::new(),
            wal_limit_bytes: None,
        }
    }

    /// Whether `other` does the same to the same objects. The tables and the limit may differ: a deploy changes the
    /// one and the source's owner the other, and neither asks for a new yes.
    fn is_same(&self, other: &Self) -> bool {
        self.action == other.action
            && self.connection_id == other.connection_id
            && self.slot_name == other.slot_name
            && self.publication == other.publication
            && self.publication_mode == other.publication_mode
            && self.server == other.server
            && self.database == other.database
    }

    /// Whether `said` has this change.
    pub(crate) fn is_in(&self, said: &[Self]) -> bool {
        said.iter().any(|change| self.is_same(change))
    }
}

/// A table that a pipeline reads the changes of, and where they go.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ReadTable {
    pub(crate) object: String,
    pub(crate) target: String,
    pub(crate) mode: String,
}

/// Everything that a pipeline reads from one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reads {
    pub(crate) connection: String,
    pub(crate) publication: Option<String>,
    pub(crate) tables: BTreeSet<ReadTable>,
}

impl Reads {
    /// Whether `slot` has the publication that these are read through.
    pub(crate) fn fit(&self, slot: &HeldSlot) -> bool {
        match &self.publication {
            Some(provided) => !slot.managed && slot.publication == *provided,
            None => slot.managed,
        }
    }
}

/// The name of a pipeline's slots, and of the publications that Krishiv makes for them: 34 characters that
/// `PostgreSQL` takes without quotes.
pub(crate) fn slot_name(pipeline: Uuid) -> String {
    let id = PipelineId::from_uuid(pipeline).to_string();
    let plain = id.rsplit('_').next().unwrap_or_default();
    format!("krishiv_{plain}")
}

/// What `run` reads the changes of, by connection.
///
/// # Errors
/// Two flows name different publications for one source, a table is read twice into one dataset, or there are more
/// than [`MAX_STREAMS`].
pub(crate) fn reads_of(
    run: &DryRun,
    sources: &[Source],
) -> Result<BTreeMap<Uuid, Reads>, ApiError> {
    let mut found: BTreeMap<Uuid, Reads> = BTreeMap::new();
    let mut streams = 0;
    let kept = run
        .members
        .iter()
        .filter(|member| member.class != DatasetClass::Removed);
    for (member, read) in kept.flat_map(|m| m.changes.iter().map(move |read| (m, read))) {
        let connection = sources
            .iter()
            .filter(|source| source.dataset == member.name && source.name == read.connection)
            .find_map(|source| source.connection_id)
            .ok_or_else(|| internal("a dataset reads changes through a connection of no source"))?;
        let reads = found.entry(connection).or_insert_with(|| Reads {
            connection: read.connection.clone(),
            publication: read.publication.clone(),
            tables: BTreeSet::new(),
        });
        if reads.publication != read.publication {
            return Err(unsupported(format!(
                "The flows that read `{}` name different publications. One pipeline reads a source through one.",
                read.connection
            )));
        }
        let twice = reads
            .tables
            .iter()
            .any(|table| table.object == read.object && table.target == member.name);
        if twice {
            return Err(unsupported(format!(
                "`{}` reads the changes of `{}` twice.",
                member.name, read.object
            )));
        }
        reads.tables.insert(ReadTable {
            object: read.object.clone(),
            target: member.name.clone(),
            mode: read.mode.clone(),
        });
        streams += 1;
    }
    if streams > MAX_STREAMS {
        return Err(ApiError::unprocessable(format!(
            "The pipeline reads the changes of {streams} tables: at most {MAX_STREAMS} are possible."
        )));
    }
    Ok(found)
}

fn unsupported(message: String) -> ApiError {
    ApiError::unprocessable(message).with_class(FLOW_UNSUPPORTED, None)
}

fn mode_of(managed: bool) -> PublicationMode {
    if managed {
        PublicationMode::Managed
    } else {
        PublicationMode::Provided
    }
}

/// The slot that `reads` needs on `connection`.
pub(crate) async fn wanted(
    slots: &dyn Slots,
    tx: &mut TenantTx,
    subject: &Subject,
    connection: Uuid,
    reads: &Reads,
) -> Result<WantedSlot, ApiError> {
    let facts = slots.facts(tx, subject, connection).await?;
    if let Some(reader) = facts.read_by {
        return Err(already_read(reader, &reads.connection));
    }
    let name = slot_name(subject.pipeline_id);
    let tables: BTreeSet<String> = reads.tables.iter().map(|t| t.object.clone()).collect();
    Ok(WantedSlot {
        connection_id: connection,
        publication: reads.publication.clone().unwrap_or_else(|| name.clone()),
        managed: reads.publication.is_none(),
        slot_name: name,
        server: facts.server,
        database: facts.database,
        tables: tables.into_iter().collect(),
        wal_limit_bytes: facts.wal_limit_bytes,
    })
}

fn already_read(reader: Uuid, connection: &str) -> ApiError {
    let mut facts = Map::new();
    let reader = PipelineId::from_uuid(reader).to_string();
    facts.insert("pipeline_id".to_owned(), json!(reader));
    ApiError::new(
        ErrorCode::Conflict,
        format!("The pipeline {reader} already reads the changes of `{connection}`."),
    )
    .with_class(SOURCE_ALREADY_READ, None)
    .with_hint("Add the tables to that pipeline: one slot on a source serves them all.")
    .with_facts(facts)
}

/// What a deploy of `run` does with the slots of `subject`.
///
/// # Errors
/// A slot that it needs is on its way out, another pipeline reads the source, or the publication of a slot would
/// change.
pub(crate) async fn changes(
    slots: Option<&Arc<dyn Slots>>,
    tx: &mut TenantTx,
    subject: &Subject,
    run: &DryRun,
    sources: &[Source],
) -> Result<Vec<PlannedSlot>, ApiError> {
    let reads = reads_of(run, sources)?;
    let Some(slots) = slots else {
        return if reads.is_empty() {
            Ok(Vec::new())
        } else {
            Err(unsupported(
                "The changes of a database cannot be read in this installation.".to_owned(),
            ))
        };
    };
    let held = slots.of_pipeline(tx, subject).await?;
    let mut planned = Vec::new();
    for (connection, reads) in &reads {
        let wanted = wanted(slots.as_ref(), tx, subject, *connection, reads).await?;
        // Nothing of one that is only recorded is on the source. A deploy that came to nothing may have left the record,
        // so it is nobody's yes to the slot that the next run makes.
        let there = held
            .iter()
            .find(|slot| slot.connection_id == *connection && !only_recorded(slot));
        let Some(slot) = there else {
            planned.push(PlannedSlot::create(&wanted));
            continue;
        };
        in_the_way(slot)?;
        same_publication(slot, reads)?;
    }
    // A run of the live version can make a slot that is only recorded, before this deploy is live.
    let by_live = read_by_live(tx, subject.pipeline_id).await?;
    let unused = held.iter().filter(|slot| {
        !reads.contains_key(&slot.connection_id)
            && (!only_recorded(slot) || by_live.contains(&slot.connection_id))
            && matches!(slot.standing, SlotStanding::Usable | SlotStanding::Lost)
    });
    planned.extend(unused.map(PlannedSlot::drop_of));
    Ok(planned)
}

/// The connections that the live version of `pipeline` reads changes through: none without one.
async fn read_by_live(tx: &mut TenantTx, pipeline: Uuid) -> Result<BTreeSet<Uuid>, ApiError> {
    match live_plan(tx, pipeline).await {
        Ok((_, live)) => Ok(reads_of(&live.run, &live.sources)?.into_keys().collect()),
        Err(e) if e.class() == Some(NOT_DEPLOYED) => Ok(BTreeSet::new()),
        Err(e) => Err(e),
    }
}

/// Refuses to read through `slot` what the files read through another publication.
fn same_publication(slot: &HeldSlot, reads: &Reads) -> Result<(), ApiError> {
    if reads.fit(slot) {
        return Ok(());
    }
    Err(ApiError::new(
        ErrorCode::NotReady,
        format!(
            "The slot `{}` reads the publication `{}`, and the files name another one.",
            slot.slot_name, slot.publication
        ),
    )
    .with_class(FLOW_UNSUPPORTED, None)
    .with_hint(
        "Deploy without the tables of this connection first, which drops the slot, and then with them.",
    ))
}

/// Whether nothing of `slot` is on the source: no run had the permission to make it.
pub(crate) fn only_recorded(slot: &HeldSlot) -> bool {
    slot.standing == SlotStanding::Usable && !slot.begun
}

/// What a sync again of a table read through `connection` does with the slot there, for the live version of `subject`.
///
/// # Errors
/// The slot could not be dropped before, another pipeline reads the source, or the live version does not read it.
pub(crate) async fn resync_changes(
    slots: &dyn Slots,
    tx: &mut TenantTx,
    subject: &Subject,
    connection: Uuid,
) -> Result<Vec<PlannedSlot>, ApiError> {
    let held = slots.of_pipeline(tx, subject).await?;
    let slot = held.iter().find(|slot| slot.connection_id == connection);
    let mut changes = Vec::new();
    if let Some(slot) = slot {
        match slot.standing {
            SlotStanding::Usable if !only_recorded(slot) => return Ok(changes),
            // Nothing of it is on the source: the next run makes it.
            SlotStanding::Usable => {}
            SlotStanding::Lost => changes.push(PlannedSlot::drop_of(slot)),
            SlotStanding::Dropping => {}
            SlotStanding::Orphaned => in_the_way(slot)?,
        }
    }
    let (_, live) = live_plan(tx, subject.pipeline_id).await?;
    let reads = reads_of(&live.run, &live.sources)?;
    let reads = reads.get(&connection).ok_or_else(|| {
        ApiError::new(
            ErrorCode::Conflict,
            "The deployed version does not read this source any more.",
        )
    })?;
    let wanted = wanted(slots, tx, subject, connection, reads).await?;
    changes.push(PlannedSlot::create(&wanted));
    Ok(changes)
}

/// Refuses a sync again that does something to the slot which the person was not told.
pub(crate) fn told(changes: &[PlannedSlot], said: &[PlannedSlot]) -> Result<(), ApiError> {
    if changes.iter().all(|change| change.is_in(said)) {
        return Ok(());
    }
    let mut facts = Map::new();
    facts.insert("slots".to_owned(), json!(changes));
    Err(ApiError::new(
        ErrorCode::Conflict,
        "The replication slot changed since this was asked for: syncing the table now drops it or makes a new one.",
    )
    .with_class(CONFIRMATION_REQUIRED, None)
    .with_hint("Ask again for the table to be synced, and confirm the new request.")
    .with_facts(facts))
}

/// The refusal to record a slot that the confirmed plan does not have.
fn not_as_planned(wanted: &WantedSlot) -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        format!(
            "The replication slot `{}` or its connection changed since the plan that was confirmed.",
            wanted.slot_name
        ),
    )
    .with_hint("Look at the plan again, and deploy it.")
}

/// Refuses a slot that is on its way out.
pub(crate) fn in_the_way(slot: &HeldSlot) -> Result<(), ApiError> {
    let (message, hint) = match slot.standing {
        SlotStanding::Usable | SlotStanding::Lost => return Ok(()),
        SlotStanding::Dropping => (
            format!(
                "The replication slot `{}` is being dropped.",
                slot.slot_name
            ),
            "Try again when it is gone.",
        ),
        SlotStanding::Orphaned => (
            format!(
                "The replication slot `{}` of an earlier deploy could not be dropped.",
                slot.slot_name
            ),
            "Drop it again in the slots of the connection, or drop it by hand and mark it as handled.",
        ),
    };
    let mut facts = Map::new();
    facts.insert("slot_name".to_owned(), json!(slot.slot_name));
    Err(ApiError::new(ErrorCode::Conflict, message)
        .with_class(SLOT_ORPHANED, None)
        .with_hint(hint)
        .with_facts(facts))
}

/// Refuses a deploy with a change in `planned` that `given` does not confirm, and a confirmation of no change.
pub(crate) fn confirmed(
    planned: &[PlannedSlot],
    given: &[SlotConfirmation],
) -> Result<(), ApiError> {
    if given
        .iter()
        .any(|yes| !planned.iter().any(|p| yes.is_for(p)))
    {
        return Err(bad_field(
            "slot_confirmations",
            "confirms a change that the plan does not make",
        ));
    }
    let open: Vec<&PlannedSlot> = planned
        .iter()
        .filter(|change| !given.iter().any(|yes| yes.is_for(change)))
        .collect();
    if open.is_empty() {
        return Ok(());
    }
    let mut facts = Map::new();
    facts.insert("slots".to_owned(), json!(open));
    Err(ApiError::new(
        ErrorCode::Conflict,
        "This deploy makes or drops a replication slot on a source's database.",
    )
    .with_class(CONFIRMATION_REQUIRED, None)
    .with_hint("Deploy again with a confirmation for each entry of `slots`.")
    .with_facts(facts))
}

/// What a caller is shown of a slot before it stands still or goes.
fn at_stake(slot: &HeldSlot, now_us: i64) -> Value {
    let loss = match (slot.safe_wal_size, slot.wal_rate) {
        (Some(room), Some(rate)) if room > 0 && rate > 0 => (room / rate)
            .checked_mul(1_000_000)
            .and_then(|us| now_us.checked_add(us))
            .and_then(|at| time_text(at).ok()),
        _ => None,
    };
    json!({
        "slot_name": slot.slot_name,
        "retained_wal_bytes": slot.retained_wal_bytes,
        "safe_wal_size": slot.safe_wal_size,
        "wal_rate": slot.wal_rate,
        "loss_expected_at": loss,
    })
}

/// Refuses to go on without the name of the pipeline's slots, `own`, in `given`, where it has one. Another name is
/// always refused: who sends it means another pipeline.
fn named(
    own: &str,
    held: &[&HeldSlot],
    given: Option<&str>,
    message: &str,
) -> Result<(), ApiError> {
    // All slots of a pipeline have one name: it has at most one on each source.
    if given == Some(own) || (given.is_none() && held.is_empty()) {
        return Ok(());
    }
    if given.is_some() {
        return Err(bad_field(
            "confirm_slot",
            "is not the name of the pipeline's slot",
        ));
    }
    let now = jiff::Timestamp::now().as_microsecond();
    let slots: Vec<Value> = held.iter().map(|slot| at_stake(slot, now)).collect();
    let mut facts = Map::new();
    facts.insert("slots".to_owned(), Value::Array(slots));
    Err(ApiError::new(ErrorCode::Conflict, message)
        .with_class(CONFIRMATION_REQUIRED, None)
        .with_hint("Send the name of the slot as `confirm_slot`.")
        .with_facts(facts))
}

impl Pipelines {
    /// The same, with the record of replication slots in `slots`.
    #[must_use]
    pub fn with_slots(mut self, slots: Arc<dyn Slots>) -> Self {
        self.slots = Some(slots);
        self
    }

    /// The slots that `subject` has.
    async fn held_slots(
        &self,
        tx: &mut TenantTx,
        subject: &Subject,
    ) -> Result<Vec<HeldSlot>, ApiError> {
        match &self.slots {
            Some(slots) => slots.of_pipeline(tx, subject).await,
            None => Ok(Vec::new()),
        }
    }

    /// Refuses to pause `subject` while the log of its slot would grow and nobody confirmed that.
    pub(crate) async fn pause_slots(
        &self,
        tx: &mut TenantTx,
        subject: &Subject,
        given: Option<&str>,
    ) -> Result<(), ApiError> {
        let held = self.held_slots(tx, subject).await?;
        let usable: Vec<&HeldSlot> = held
            .iter()
            .filter(|slot| slot.standing == SlotStanding::Usable)
            .collect();
        named(
            &slot_name(subject.pipeline_id),
            &usable,
            given,
            "The source keeps its log for this pipeline while it is paused. Once the log is over its limit, changes are \
             lost and the tables must be synced again.",
        )
    }

    /// Begins to drop the slots of `subject`, which is deleted in `tx`. Refused without the confirmation.
    pub(crate) async fn drop_slots(
        &self,
        tx: &mut TenantTx,
        subject: &Subject,
        given: Option<&str>,
        by: Uuid,
    ) -> Result<(), ApiError> {
        let Some(slots) = &self.slots else {
            return Ok(());
        };
        let held = slots.of_pipeline(tx, subject).await?;
        let there: Vec<&HeldSlot> = held
            .iter()
            .filter(|slot| matches!(slot.standing, SlotStanding::Usable | SlotStanding::Lost))
            .collect();
        named(
            &slot_name(subject.pipeline_id),
            &there,
            given,
            "Deleting this pipeline drops its replication slot on the source's database. Its tables stay.",
        )?;
        for slot in there {
            slots.begin_drop(tx, subject, slot.id, by).await?;
        }
        Ok(())
    }

    /// Records the slots that the deployed version needs, before a run can make them.
    pub(crate) async fn reserve_slots(
        &self,
        tx: &mut TenantTx,
        subject: &Subject,
        planned: &Planned,
        by: Uuid,
    ) -> Result<(), ApiError> {
        let reads = reads_of(&planned.run, &planned.sources)?;
        if reads.is_empty() {
            return Ok(());
        }
        let slots = self
            .slots
            .as_ref()
            .ok_or_else(|| internal("a deployed version reads changes and nothing keeps slots"))?;
        let held = slots.of_pipeline(tx, subject).await?;
        for (connection, reads) in &reads {
            let wanted = wanted(slots.as_ref(), tx, subject, *connection, reads).await?;
            let there = held
                .iter()
                .find(|slot| slot.connection_id == *connection && !only_recorded(slot));
            match there {
                Some(slot) => same_publication(slot, reads)?,
                // The run makes what is recorded here, so it must be what a person confirmed with this plan.
                None if PlannedSlot::create(&wanted).is_in(&planned.slots) => {}
                None => return Err(not_as_planned(&wanted)),
            }
            slots.reserve(tx, subject, &wanted, by).await?;
        }
        Ok(())
    }
}

/// Begins the drops that the deployed plan has, which a person confirmed with the deploy. A record that an earlier
/// deploy left, of a slot that nothing made, goes without a yes.
pub(crate) async fn drop_unused(
    slots: Option<&Arc<dyn Slots>>,
    tx: &mut TenantTx,
    subject: &Subject,
    planned: &Planned,
    by: Uuid,
) -> Result<(), ApiError> {
    let drops = |slot: &HeldSlot| {
        let connection = ConnectionId::from_uuid(slot.connection_id).to_string();
        planned.slots.iter().any(|change| {
            change.action == SlotAction::Drop
                && change.connection_id == connection
                && change.slot_name == slot.slot_name
        })
    };
    let Some(slots) = slots else {
        return Ok(());
    };
    let reads = reads_of(&planned.run, &planned.sources)?;
    for slot in slots.of_pipeline(tx, subject).await? {
        let left = only_recorded(&slot) && !reads.contains_key(&slot.connection_id);
        if left || drops(&slot) {
            slots.begin_drop(tx, subject, slot.id, by).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
