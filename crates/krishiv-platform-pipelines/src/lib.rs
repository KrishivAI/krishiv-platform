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
mod engine_calls;
mod events;
mod expectations;
mod feed;
mod graph;
mod lease;
mod left;
mod measure;
mod owner;
mod pause;
pub mod pipelines;
mod plan;
pub mod project;
mod record;
pub mod rewrite;
mod routes;
pub mod run_state;
mod runs;
pub mod seams;
mod settings;
mod settle;
pub mod storage;
mod supervisor;
mod sweeper;
mod transfer;
mod triggers;

use krishiv_platform_store::owned::OwnedKind;

pub use advance::{
    COMPUTE_LOST, DRIVER_REPLACED, OWNER_DIFFERS, OWNER_MAY_NOT_USE_COMPUTE, Progress, RUN_ENDED,
    RUN_FAILED, RUN_LOST, RUN_STALE, Told,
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
    USER_CODE_REQUIRES_OWNER, USER_CODE_UNSUPPORTED,
};
pub use routes::{entries, mount};
pub use runs::{CONTINUOUS, MAY_LOSE_DATA, NOT_DEPLOYED, RUN_ACTIVE, RUN_UNAVAILABLE};
pub use settle::DEPLOY_NOT_SENT;
pub use supervisor::{Carried, GAVE_UP, Supervisor};
pub use sweeper::Swept;

/// The rows whose owner this crate keeps.
pub const OWNED_KINDS: &[OwnedKind] = &[OwnedKind {
    table: "pipelines",
    kind: "'pipeline'",
    owner: "owner_principal",
    // Its runs use the owner's rights, so it waits until the new owner has started it: at once when it is deployed,
    // and else from its first deploy.
    touch: "version = version + 1, updated_at = now(), \
            owner_unasked = engine_state IS NULL, \
            engine_state = CASE WHEN engine_state IS NOT NULL THEN 'awaiting_owner' END",
    live: "deleted_at IS NULL",
}];

pub use feed::PipelineFeedHold;
