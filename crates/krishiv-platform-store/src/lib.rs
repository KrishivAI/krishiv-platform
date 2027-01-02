// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform store (layer 1): the only crate that holds a database pool.
//!
//! - [`Store`]: the four pools and the entry points: a workspace's or an organization's transaction, with the
//!   tenancy settings already set, and the two named cross-organization entry points.
//! - [`flags`]: feature flags' rows and a workspace's evaluation.
//! - [`clock`]: the one clock of decisions, which a test can move.
//! - [`cost_tag_values`]: which values of a cost tag count under their own name in a month, at most 1,000 from clients.
//! - [`cost_tags`]: the cost tag keys an organization declares, and the rules for tags on objects and queries.
//! - [`doctor`]: the database checks of `platformd doctor`.
//! - [`program_secret`]: the hashes of the programs' bootstrap secrets.
//! - [`install`]: the install's identity (organization id, region, cell), written once by `platformd init`.
//! - [`restore`]: what a restored database's rows become, table by table, and the hold that follows.
//! - [`rights_session`]: the id of an engine session, with a mark of its principal's rights.
//! - [`roles`]: the five database roles and the SQL that makes them.
//! - [`migrate`](mod@migrate): the embedded, forward-only migrations and the schema's compatibility row.
//! - [`queue`]: leases with a fencing epoch, and the one housekeeping loop other areas register work in.
//! - [`outbox`]: events appended in the change's transaction, the relay that gives them positions, reads after a
//!   position and the removal of old rows.
//! - [`listen`]: wake-ups from `LISTEN` for a loop that crosses organizations, with its own timer beside them.
//! - [`owned`]: the kinds of object a principal owns, which modules register and identity lists and moves.
//! - [`records`]: the records tables' housekeeping work (the denial counter sweeps, the day partitions).
//! - [`SessionLock`]: the lock of work that takes several transactions, on a connection of its own.
//! - [`settings`]: the workspace settings that more than one module reads.
//! - [`table_stats`]: the removal of old table statistics.
//! - [`ways_in`]: who has a way to sign in under the organization's setting, and the locks of the changes that ask.
//! - [`webhooks`]: what holds the outbox's rows back for a webhook endpoint that is behind.

pub mod clock;
pub mod cost_tag_values;
pub mod cost_tags;
pub mod doctor;
mod error;
pub mod flags;
pub mod install;
pub mod listen;
pub mod migrate;
pub mod notices;
pub mod onboarding;
pub mod outbox;
pub mod owned;
pub mod owner_team;
pub mod program_secret;
pub mod queue;
pub mod quotas;
pub mod records;
pub mod report_token;
pub mod restore;
pub mod result_shares;
pub mod rights_session;
pub mod roles;
pub mod session_grants;
mod session_lock;
pub mod settings;
mod store;
pub mod table_stats;
pub mod ways_in;
pub mod webhooks;

pub use error::StoreError;
pub use listen::{OnPayload, Wakes};
pub use session_lock::SessionLock;
pub use store::{
    AUTHORITY_FINGERPRINT_KEY, CrossOrgTx, HousekeepingTx, PoolFigures, PositionTx, Store,
    StoreConfig, TenantTx,
};
