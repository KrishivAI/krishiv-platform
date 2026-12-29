// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One file per feature: its entries in the public route list and its mounts. A route added to a feature changes that
//! feature's file only; [`super::routes`] orders the entries and the start orders the mounts.

pub(super) mod access;
pub(super) mod catalog;
pub(super) mod computes;
pub(super) mod connections;
pub(super) mod cost;
pub(super) mod dashboards;
pub(super) mod health;
pub(super) mod home;
pub(super) mod identity;
pub(super) mod jobs;
pub(super) mod mcp;
pub(super) mod notebooks;
pub(super) mod proposals;
pub(super) mod records;
pub(super) mod webhooks;
