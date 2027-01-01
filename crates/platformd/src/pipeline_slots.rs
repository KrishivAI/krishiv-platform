// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`CatalogSlots`]: the replication slots of the pipelines, in the catalog module's record of them; and the loop that
//! drops and reads them on their sources ([`sweep_slots`]). Neither reaches a source itself: that is the work of the
//! program with the role `external`, which the record's `SourceTasks` asks.

use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_catalog::connections::Connections;
use krishiv_platform_catalog::context::store::{Author, Tenant};
use krishiv_platform_catalog::slots::life::{self, LifeRow, NewSlot, Permission, Swept};
use krishiv_platform_pipelines::seams::{SeamFuture, Subject};
use krishiv_platform_pipelines::slot_seams::{
    HeldSlot, SlotEvent, SlotPermission, SlotReport, SlotStanding, Slots, SourceFacts, WantedSlot,
};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::connection_access::ConnectionGrants;
use crate::log_text::log_error;
use crate::serve::log;

/// How long the loop waits between two looks for drops and readings that are due.
const SWEEP_EVERY: Duration = Duration::from_secs(10);

/// The catalog's record of replication slots, for the pipelines.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CatalogSlots;

const fn place(subject: &Subject) -> Tenant {
    Tenant {
        org_id: subject.org_id,
        workspace_id: subject.workspace_id,
    }
}

fn held(row: LifeRow, server: String) -> HeldSlot {
    HeldSlot {
        id: row.id,
        begun: row.state != "creating" || row.begun(),
        connection_id: row.connection_id,
        standing: match row.state.as_str() {
            "lost" => SlotStanding::Lost,
            "dropping" => SlotStanding::Dropping,
            "orphaned" => SlotStanding::Orphaned,
            _ => SlotStanding::Usable,
        },
        publication: row.publication.unwrap_or_default(),
        managed: row.publication_mode.as_deref() == Some("managed"),
        server,
        database: row.database_name.unwrap_or_default(),
        slot_name: row.slot_name,
        retained_wal_bytes: row.retained_wal_bytes,
        safe_wal_size: row.safe_wal_size,
        wal_rate: row.wal_rate,
    }
}

impl Slots for CatalogSlots {
    fn facts<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        connection: Uuid,
    ) -> SeamFuture<'a, SourceFacts> {
        Box::pin(async move {
            let facts =
                life::source_facts(tx, place(subject), connection, subject.pipeline_id).await?;
            Ok(SourceFacts {
                server: facts.server,
                database: facts.database,
                wal_limit_bytes: facts.wal_limit_bytes,
                read_by: facts.read_by,
            })
        })
    }

    fn of_pipeline<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
    ) -> SeamFuture<'a, Vec<HeldSlot>> {
        Box::pin(async move {
            let at = place(subject);
            let mut slots = Vec::new();
            for row in life::of_pipeline(tx, at, subject.pipeline_id).await? {
                let server = life::server_of(tx, at, row.connection_id).await?;
                slots.push(held(row, server.unwrap_or_default()));
            }
            Ok(slots)
        })
    }

    fn reserve<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        wanted: &'a WantedSlot,
        by: Uuid,
    ) -> SeamFuture<'a, Uuid> {
        Box::pin(async move {
            let author = Author {
                org_id: subject.org_id,
                workspace_id: subject.workspace_id,
                principal_id: by,
            };
            let new = NewSlot {
                connection_id: wanted.connection_id,
                pipeline_id: subject.pipeline_id,
                slot_name: wanted.slot_name.clone(),
                publication: wanted.publication.clone(),
                managed_publication: wanted.managed,
                server: wanted.server.clone(),
                database: wanted.database.clone(),
                tables: wanted.tables.clone(),
                wal_limit_bytes: wanted.wal_limit_bytes,
                // The run that makes the slot reports the server.
                system_identifier: None,
            };
            life::reserve(tx, author, &new).await
        })
    }

    fn begin_drop<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        id: Uuid,
        by: Uuid,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move { life::begin_drop(tx, place(subject), id, by).await.map(drop) })
    }

    fn starting<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        id: Uuid,
    ) -> SeamFuture<'a, SlotPermission> {
        Box::pin(async move {
            Ok(match life::starting(tx, place(subject), id).await? {
                Permission::Existing => SlotPermission::Existing,
                Permission::CreateConfirmed => SlotPermission::CreateConfirmed,
                Permission::ResumeCreation => SlotPermission::ResumeCreation,
            })
        })
    }

    fn reported<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        report: &'a SlotReport,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let (at, id) = (place(subject), report.slot_id);
            match &report.event {
                SlotEvent::Made {
                    system_identifier,
                    resumed,
                } => life::made(tx, at, id, subject.owner, system_identifier, *resumed).await,
                SlotEvent::Refused => life::creation_refused(tx, at, id).await,
            }
        })
    }

    fn reading<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        running: bool,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let at = place(subject);
            for slot in life::of_pipeline(tx, at, subject.pipeline_id).await? {
                life::reading(tx, at, slot.id, running).await?;
            }
            Ok(())
        })
    }
}

/// The connections as the loop and the routes use them.
pub(crate) fn connections(store: Store) -> Connections {
    Connections::new(store, Arc::new(ConnectionGrants))
}

/// Asks for the drops and the readings that are due, until `stop`.
pub(crate) async fn sweep_slots(connections: Connections, stop: impl Future<Output = ()> + Send) {
    tokio::pin!(stop);
    let work = async {
        loop {
            tell("cdc_slot_drop", connections.sweep_drops().await, true);
            // A reading every minute for each slot is no news.
            tell("cdc_slot_check", connections.sweep_checks().await, false);
            tokio::time::sleep(SWEEP_EVERY).await;
        }
    };
    tokio::select! {
        () = &mut stop => {}
        () = work => {}
    }
}

fn tell(what: &str, swept: Result<Swept, ApiError>, each: bool) {
    match swept {
        Ok(swept) => {
            if each && swept.done > 0 {
                log(&format!("{what}s_swept"), &format!("took {}", swept.done));
            }
            for error in &swept.failed {
                log_error(&format!("{what}_failed"), None, error);
            }
        }
        Err(error) => log_error(&format!("{what}_pass_failed"), None, &error),
    }
}
