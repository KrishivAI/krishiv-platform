- Internal: a finished run can be repaired: the tasks that did not succeed run again, with every task after them, with
  the job's current version or the run's original one; the other tasks keep their results. Not yet served by
  `platformd`.
- Upgrade: migration `jobs_core` adds the column `runs.first_run_as` and the index `task_attempts_session_owed`, both
  empty until jobs ship; nothing to do on upgrade.
