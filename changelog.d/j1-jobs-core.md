- Upgrade: migration `jobs_core` adds the jobs tables (`jobs`, `job_versions`, `job_triggers`, `runs`,
  `task_attempts`, `task_values`, `job_run_events`), empty until jobs ship; nothing to do on upgrade.
- Internal: the jobs module's shapes (states, the job definition and its checks, retry and lease rules, routes not
  yet mounted) and the scheduled-job journey's tests, ignored until each step lands.
- Internal: the job routes (create, list, read, change with a new version, delete, versions) with their store
  code, not yet served by `platformd`.
- Internal: the cron evaluator (daylight saving included); saving or resuming a job sets each trigger's next fire,
  and a schedule that is not valid or can never fire is refused.
- Internal: the scheduler's Trigger pass: a due cron starts one run per instant across copies, missed fires are
  recorded as skipped runs, and the overlap policies `skip`, `queue` and `replace` apply; not yet run by `platformd`.
- Internal: the scheduler's Dispatch pass: ready tasks are claimed under a 30-second lease, at most 100 running per
  workspace; a run behind an active one, or over the limit, waits with its reason; not yet run by `platformd`.
- Internal: `GET /jobs/fires` lists when the jobs' schedules fire in a range of up to 31 days, and
  `GET /jobs/fires/preview` the next fires of a schedule that is not saved; not yet served by `platformd`. A job cannot be
  named `fires`, nor have a name in the form of an id.
- Internal: the jobs executor's outcome step: a task's end starts the tasks that follow it (`run_if`: `all_succeeded`,
  `any_failed`, `all_done`), its retry (backoff at most 15 minutes) or the run's end, in one commit; a copy whose lease
  was taken over writes nothing. Not yet run by `platformd`.
- Internal: the scheduler's Reaper pass: a task whose copy died is taken over by another copy; when its work is gone it is
  repeated (at most 3 times without using a retry, never for free once a statement of it finished), and the repeat waits
  until the old work is confirmed stopped. Not yet run by `platformd`.
- Internal: cancel a run (`POST /runs/{run}:cancel`), and deleting a job with an active run answers `409` unless
  `cancel_runs=true`; not yet served by `platformd`.
- Internal: a job's definition is changed only by the principal its runs execute as; another person with WRITE names
  themselves in `run_as`, and later runs execute as them. Not yet served by `platformd`.
- Internal: the SQL task: a task's statements run in order in one engine session, each under a query id stored before it is
  sent; another copy goes on at the first statement with no recorded outcome, and a copy that cannot renew its lease
  for 30 seconds stops. Not yet run by `platformd`, and no engine is connected to it yet.
- Internal: `GET /metrics` gains the jobs metrics `krishiv_platform_jobs_*`: runs that ended by state and trigger, their
  duration, how long tasks waited past their due time, waiting runs by reason, leases lost and taken over. They show once
  jobs run.
- Internal: a job carries its last 10 runs (`recent_runs`), a job's and a run's principals carry their `name`, and the API
  documents name the query parameters of the jobs, runs and fires routes. Not yet served by `platformd`.
- Internal: a run that takes longer than its job's `timeout_seconds` ends `timed_out`, and an engine session that a task
  left open is closed. Not yet served by `platformd`.
