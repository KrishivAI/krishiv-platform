// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Pipelines: their records, files, versions and rights.
//!
//! A pipeline is a set of SQL, Python and YAML files that the engine turns into tables. This crate keeps the files and
//! says who may see and change them. It keeps which version is deployed too, and deploys through the traits of [`seams`]:
//! it never runs Python itself and never reads the engine's state itself.

mod advance;
pub mod api;
mod asks;
mod checks;
mod dataset_pages;
mod dataset_state;
mod dataset_use;
mod datasets;
mod deploy;
mod events;
mod expectations;
mod feed;
mod graph;
mod lease;
mod left;
mod measure;
mod pause;
pub mod pipelines;
mod plan;
pub mod project;
mod record;
mod resync;
pub mod rewrite;
mod routes;
pub mod run_state;
mod runs;
pub mod seams;
mod settle;
mod slot_plan;
pub mod slot_seams;
pub mod storage;
mod stream_pages;
mod stream_report;
mod stream_routes;
mod stream_start;
mod streams;
mod supervisor;
mod sweeper;
mod triggers;

use krishiv_platform_store::owned::OwnedKind;

pub use advance::{
    COMPUTE_LOST, DRIVER_REPLACED, Progress, RUN_ENDED, RUN_FAILED, RUN_LOST, RUN_STALE,
};
pub use checks::NOT_FOUND;
pub use dataset_use::Rolled;
pub use deploy::{DEPLOY_RUNNING, DEPLOY_UNAVAILABLE, NO_OPEN_DEPLOY, VERSION_DIVERGED};
pub use expectations::Check;
pub use left::Left;
pub use pause::{AWAITING_OWNER, PAUSED};
pub use pipelines::Pipelines;
pub use plan::{
    CHECK_ACTION_UNSUPPORTED, DECISION_REQUIRED, FLOW_UNSUPPORTED, PLAN_STALE, TARGET_EXISTS,
    USER_CODE_REQUIRES_OWNER,
};
pub use resync::CANNOT_REPLAY;
pub use routes::{entries, mount};
pub use runs::{CONTINUOUS, MAY_LOSE_DATA, NOT_DEPLOYED, RUN_ACTIVE, RUN_UNAVAILABLE};
pub use settle::DEPLOY_NOT_SENT;
pub use slot_plan::{
    CONFIRMATION_REQUIRED, MAX_STREAMS, PlannedSlot, PublicationMode, SLOT_LOST, SLOT_ORPHANED,
    SOURCE_ALREADY_READ, SlotAction, SlotConfirmation,
};
pub use supervisor::{Carried, GAVE_UP, Supervisor};
pub use sweeper::Swept;

/// The rows whose owner this crate keeps.
pub const OWNED_KINDS: &[OwnedKind] = &[OwnedKind {
    table: "pipelines",
    kind: "'pipeline'",
    owner: "owner_principal",
    touch: "version = version + 1, updated_at = now()",
    live: "deleted_at IS NULL",
}];

pub use feed::PipelineFeedHold;
