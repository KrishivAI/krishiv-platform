// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! How work reaches a customer's server. `platformd` opens no connection to one: it records what has to be done, and
//! an instance that may reach the server takes it. This crate asks through [`SourceTasks`], and the answers come back
//! to [`life::end_drop`](super::life::end_drop), [`monitor::record`](super::monitor::record) and
//! [`setup_check::end`](super::setup_check::end).
//!
//! Each call writes only in the transaction it is given, so a change and the work it asks for are kept together or
//! not at all.

use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use super::setup_check::CdcCheckRequest;
use crate::connections::RightsFuture;
use crate::context::store::Tenant;

/// The class of the refusal when nothing on this install reaches a customer's server.
pub const NO_WORKER: &str = "KRISHIV_CONNECTION_NO_WORKER";

/// The drop of a slot and, if the platform made it, of the publication with the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropTask {
    /// The task, and the operation that shows it.
    pub task_id: Uuid,
    /// The slot's record.
    pub slot_id: Uuid,
    /// The connection to sign in with, as its role that follows changes.
    pub connection_id: Uuid,
    /// The connection's version when this was asked.
    pub connection_version: i64,
    /// The slot's name, which is also the publication's.
    pub slot_name: String,
    /// The server that the slot was made on. Another one is left alone.
    pub system_identifier: String,
    /// The database that the slot was made in.
    pub database: String,
    /// Whether the publication is the platform's, so that it goes too.
    pub publication: bool,
    /// The principal who confirmed the drop.
    pub by: Uuid,
}

/// The check of a source before a change stream.
#[derive(Debug, Clone)]
pub struct SetupTask<'a> {
    /// The task, and the operation that shows it.
    pub task_id: Uuid,
    /// The connection to sign in with, as its role that follows changes.
    pub connection_id: Uuid,
    /// The connection's version when this was asked.
    pub connection_version: i64,
    /// What to check.
    pub request: &'a CdcCheckRequest,
    /// The principal who asked.
    pub by: Uuid,
}

/// A reading of a slot for the monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadTask {
    /// The slot's record.
    pub slot_id: Uuid,
    /// The connection to sign in with, as its role that reads.
    pub connection_id: Uuid,
    /// The slot's name.
    pub slot_name: String,
}

/// What asks for work on a customer's server.
pub trait SourceTasks: Send + Sync {
    /// Whether anything on this install takes such work. When not, nothing is asked and the caller says so.
    fn ready(&self) -> bool;

    /// Asks for a drop. A reader's session is never ended, and a server or a database that differs is left alone.
    ///
    /// A pipeline's next slot has the same name on the same server, so an old task must not run late. The worker calls
    /// [`life::hand_out_drop`](super::life::hand_out_drop) before it touches the source, leaves the source alone when
    /// that answers nothing (also for a task that it got a second time), and else has closed its connection within the
    /// time that it answers.
    fn drop_slot<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        tenant: Tenant,
        task: &'a DropTask,
    ) -> RightsFuture<'a, ()>;

    /// Asks for a check of the source.
    fn check_setup<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        tenant: Tenant,
        task: &'a SetupTask<'a>,
    ) -> RightsFuture<'a, ()>;

    /// Asks for a reading of a slot.
    fn read_slot<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        tenant: Tenant,
        task: &'a ReadTask,
    ) -> RightsFuture<'a, ()>;
}

/// An install where nothing reaches a customer's server.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoWorker;

fn refused<'a>() -> RightsFuture<'a, ()> {
    Box::pin(async {
        Err(StoreError::Refused(
            "nothing on this install reaches a customer's server".to_owned(),
        ))
    })
}

impl SourceTasks for NoWorker {
    fn ready(&self) -> bool {
        false
    }

    fn drop_slot<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Tenant,
        _: &'a DropTask,
    ) -> RightsFuture<'a, ()> {
        refused()
    }

    fn check_setup<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Tenant,
        _: &'a SetupTask<'a>,
    ) -> RightsFuture<'a, ()> {
        refused()
    }

    fn read_slot<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Tenant,
        _: &'a ReadTask,
    ) -> RightsFuture<'a, ()> {
        refused()
    }
}
