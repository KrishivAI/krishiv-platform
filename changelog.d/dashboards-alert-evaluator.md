- Added: the server evaluates the enabled alerts on their schedule: it starts each due alert's statement as the
  principal the alert runs as, judges the rows, and keeps the state and the recent evaluations. Alerts send no messages
  yet. Its metrics: `krishiv_platform_dashboards_alert_evaluations_total`, `_alert_start_delay_seconds` and `_alerts_firing`.
- Upgrade: the migration adds the column `firing` and an index to the table `alert_states`, lets the
  cross-organization role read that column, and lets `console_statements.origin` also be `alert`; it changes no row.
  Alerts that were saved and turned on before start to run, and use their compute, after the upgrade.
