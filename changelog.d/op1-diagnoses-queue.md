- Upgrade: a migration adds the tables of failure diagnosis (`query_diagnoses`, `query_diagnoses_due`,
  `query_diagnoses_first_pass`) with a daily partition of `query_diagnoses` for every day `query_history` has one; an
  install with years of history may need a higher `max_locks_per_transaction` for it.
- Internal: each failed or cancelled end of a query, and every replace of a history row, queues the query for diagnosis.
- Internal: the housekeeping task `records.diagnoses` takes the queue every 30 seconds and stores, for each failed or
  cancelled query, its cause, the rule and the facts the rule read; the count of stored causes is ready for the
  metric `krishiv_platform_diagnoses_total{cause}`.
- Internal: each workspace gets one first pass that queues the failed and cancelled queries ended before the upgrade.
  Upgrade: stop every copy of the old version within an hour of the upgrade; a failure an old copy writes later has no
  stored diagnosis until the workspace's row in `query_diagnoses_first_pass` is deleted, which runs the pass again.
