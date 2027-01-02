// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of alerts and budgets.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "alert_evaluations" whole,
    "alert_states" whole,
    "alert_mails" whole,
    "alert_events" whole,
    "alert_rule_state" whole,
    "alert_recipients" whole,
    "alerts" whole,
    "alert_rules" whole,
    "budget_alerts" whole,
    "budget_stops" whole,
    "budgets" whole,
];
