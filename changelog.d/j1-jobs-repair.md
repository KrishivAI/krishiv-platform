- Internal: a finished run can be repaired: the tasks that did not succeed run again, with every task after them, with
  the job's current version or the run's original one; the other tasks keep their results. A repair is refused while an
  earlier statement of its tasks may still run, unless the person accepts that (`accept_unfinished`). `platformd` does not
  run job tasks yet.
- Upgrade: migration `20261214100000_jobs_repair.sql` adds the column `runs.first_run_as` and migration
  `20261214030000_jobs_owed_closes.sql` the index `task_attempts_session_owed`, both empty until jobs ship; nothing to do on upgrade.
