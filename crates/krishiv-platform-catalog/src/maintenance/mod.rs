// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Automatic table maintenance (catalog spec section 8.2): the runs ([`runs`]) and the planner that queues them
//! ([`planner`]). The open and failed runs are rows of `maintenance_runs`.

pub mod planner;
pub mod runs;
