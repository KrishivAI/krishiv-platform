- Internal: the loop that evaluates alerts on a saved query: it starts each due alert's statement as the alert's run-as
  principal, judges the rows, and keeps the state and the recent evaluations. No server runs it yet.
  Its metrics: `krishiv_platform_dashboards_alert_evaluations_total`, `_alert_start_delay_seconds` and `_alerts_firing`.
- Upgrade: the migration adds the column `firing` and an index to the empty table `alert_states`, lets the
  cross-organization role read that column, and lets `console_statements.origin` also be `alert`; it changes no row.
