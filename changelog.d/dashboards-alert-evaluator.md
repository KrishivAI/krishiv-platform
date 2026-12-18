- Internal: the loop that evaluates alerts on a saved query: it starts each due alert's statement as the alert's run-as
  principal, judges the rows, and keeps the state and the recent evaluations. No server runs it yet.
- Upgrade: the migration adds the column `firing` to the empty table `alert_states` and lets `console_statements.origin`
  also be `alert`; it changes no row.
