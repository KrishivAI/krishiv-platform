- Upgrade: a migration adds the tables of failure diagnosis (`query_diagnoses`, `query_diagnoses_due`,
  `query_diagnoses_first_pass`) with a daily partition of `query_diagnoses` for every day `query_history` has one; an
  install with years of history may need a higher `max_locks_per_transaction` for it.
- Internal: each failed or cancelled end of a query, and every replace of a history row, queues the query for diagnosis.
