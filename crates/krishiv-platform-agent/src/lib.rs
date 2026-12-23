// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The agents module: agents as principals with an owner, their limits, the proposals they file and the record of
//! every tool call.
//!
//! The routes' bodies ([`api`]), the limits and the group document a compute takes ([`limits`]), the states of a
//! proposal ([`proposal`]), who ends a suspension ([`suspension`]) and the activity row ([`activity`]). The identity
//! crate serves the agents, their credentials and their admission to workspaces; the other shapes have no reader or
//! writer yet, and the journey tests in `tests/` are ignored until their step lands.

pub mod activity;
pub mod api;
pub mod limits;
pub mod prepare;
pub mod proposal;
pub mod suspension;
