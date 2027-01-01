// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Automatic table maintenance (catalog spec section 8.2): the runs ([`runs`]), the planner that queues them
//! ([`planner`]) and the expiry that does them ([`expiry`]). Every run is a row of `maintenance_runs`; the planner
//! removes the ended ones after 90 days.

pub mod expiry;
pub mod pins;
pub mod planner;
pub mod runs;

/// The default of `snapshot_expiry.keep_days`, for a table whose own settings and whose workspace's say nothing:
/// snapshots are kept as long as dropped tables, which is the same for every plan today.
pub(crate) const DEFAULT_KEEP_DAYS: i32 =
    (crate::trash::OPEN_EDITION_PERIOD.as_hours() / 24) as i32;
/// The default of `snapshot_expiry.enabled`.
pub(crate) const DEFAULT_EXPIRY_ENABLED: bool = true;
/// The default of `snapshot_expiry.keep_last`.
pub(crate) const DEFAULT_KEEP_LAST: i32 = 1;
