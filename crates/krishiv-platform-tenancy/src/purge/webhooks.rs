// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of webhooks.

pub(super) const ROWS: &[(&str, &str)] = &tables!["webhook_deliveries", "webhook_endpoints",];
