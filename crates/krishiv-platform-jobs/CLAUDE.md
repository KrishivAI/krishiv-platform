# krishiv-platform-jobs

Layer 3 module crate: jobs and the scheduler. No edge to another layer-3 crate: compute placement, secrets, access and sandboxes come
through traits of `krishiv-platform-api` given when `platformd` is composed. The tables are the store's
migration `jobs_core`.

## Layout
- `src/model.rs`: `RunState`, `AttemptState`, `WaitReason`, `TriggerKind`, `TaskKind`, `OverlapPolicy`: stored text
 and the moves between states (`can_move_to`).
- `src/definition.rs`: `JobDefinition` (unknown keys refused), `check()` → `Problem`s with JSON pointers; a cycle
  is `cycle: true` (`KRISHIV_JOB_CYCLE`).
- `src/cron.rs`: the one cron evaluator (`Schedule::parse`, `next_after`, `Dst`) over jiff's built-in zone database.
  `jobs.rs` writes `next_fire_at` with it on save and resume; a pause clears it.
- `src/scheduler.rs`: `AttemptKey`, `LEASE`, `RENEW_EVERY`, `MAX_LOST`, `backoff`, `after_attempt`,
  `Holder` (a loop's transaction under one holder), `event` (timeline row and outbox event under one `seq`),
  `insert_root_attempts` (called by every transaction that inserts a run; wakes Dispatch on `run_ready`).
- `src/feed.rs`: the event triggers of the Trigger loop's pass. `job_finished` reads the outbox's `run.state` rows after
  the trigger's `feed_position`; the position moves with the run's insert. Events join the trigger's run that has not
  started (`trigger_ref`, timeline `run.joined`). `lag` is the metric `trigger_lag_seconds`. `FeedHold` must go to the outbox's removal where the loops are composed.
  `jobs.rs` resolves the followed job at the save (`upstream_job_id`, never a cycle) and keeps an unchanged trigger's row.
  `file_arrived` reads `file.written` events of the watched volume; `volume_ref` and `volume_prefix` are found at the
  save through `krishiv_platform_api::volumes::VolumeReader` (`platformd`'s `JobVolumes`), asked again at every fire.
  Reading (`ingest`, into `feed_pending`) is apart from starting. Paths are on a run's own page only, for who may read
  the volume; lists and timelines give `file_count` (`trigger::without_paths`).
- `src/trigger.rs`: the Trigger loop's `pass` and `fire` (cross-organization role, one transaction per fire under its
  holder): missed fires, overlap policies, `next_fire_at`. A run that must wait for an active one is `queued` with
  `overlap_outcome = 'queued'`: Dispatch must hold it. Its writes are `GRANT` lines of `jobs_core` and entries of the
  testkit's `XORG_GRANTS` / `XORG_COLUMN_GRANTS`.
- `src/dispatch.rs`: Dispatch's pass (`Dispatch::pass`): claims ready attempts under a lease, one transaction per
  holder, behind an advisory lock per workspace so the cap is exact. An attempt held back stays `pending` with its
  wait reason (`overlap`, `concurrency`, or the placement's); only a run that has not started goes `waiting`. The
  compute comes from `krishiv_platform_api::placement::ComputePlacement`, asked before the transaction.
- `src/managed.rs`: the hidden job behind a pipeline: made and started for another module, never shown to users.
- `src/outside_task.rs`: the runner of a task whose work runs elsewhere: it asks for a step, renews its lease and passes a
  cancel on.
- `src/executor.rs`: an executor's fenced writes in tenant transactions: `renew` (answers the run's cancel mark), `end`
  (the outcome transaction) and `session_closed`. Dispatch does not claim a retry before the earlier attempt's engine
  session is recorded closed. `hold` (renewal plus a statement's start), `started`, `statement_ended` and `finish`
  (the end with the last statement's outcome) are the SQL task's.
- `src/sql_task.rs`: `SqlTask::run`, one claim or take-over of a `sql` task to its end: ids stored before calls, the
  lease renewed next to every engine call (boot-time clock), the session closed after the outcome. The engine is
  `krishiv_platform_api::task_session::TaskSessions`; no implementation yet (it needs the engine's explicit session open
  and a close that refuses for good). `SqlRunner` is the loops' way to it.
- `src/dbt.rs`: the `dbt` task: its fields and checks, dbt's arguments, what is read of `run_results.json` (untrusted),
  the error of a failed attempt. The runner and the project's files are `platformd`'s (`job_dbt.rs`, `run_dbt.py`).
- `src/dbt_results.rs`: `GET /runs/{run}/tasks/{task_key}/dbt-results`, from the file kept beside the attempt's log.
- `src/loops.rs`: `Loops::serve`: the Trigger task (its tick, and the relay's `STAMPED`: an event cannot be read before
  it has a position, so a notification at the run's end would come too early), one task for Dispatch and the Reaper (they share the executor slots),
  a task per held attempt with the `TaskRunner` of its kind, and the stop, which gives the leases back
  (`Executor::give_back`). What happens goes to the caller's `Observe`. Not started by `platformd` yet,
  which therefore does not mount the routes either (`mount`, `entries`): a run would stay `queued`.
- `src/sweeper.rs`: the Sweeper: `time_out` ends the runs past `timeout_seconds` (one transaction per run), `owed` finds
  the ended attempts whose session close is not recorded, `closed` records one. `Loops` sends the closes through
  `TaskRunner::stop`, one at a time per compute. A lost attempt whose retry is `waiting` is the Reaper's. The removal of
  job computes is not here yet. `end_queries` ends the `query_live` row that `Executor::hold` wrote for a statement
  (the store's `records::job_query`) when no engine event reached it. `Executor::refused` (through
  `sweeper::end_refused`) ends the row of a statement that the engine failed in the attempt's step.
- `src/reaper.rs`: the Reaper's pass (takes lapsed leases over, at most the copy's free slots) and what a holder
  reports: `work_gone` (ends the attempt `lost`, or `failed` when a statement of it has a recorded outcome; its retry
  stays `waiting` under this copy's lease) and `confirm` (renews that hold, or hands the retry to Dispatch). Stopping the
  old work (queries, session, sandbox) is the caller's, not here yet.
- `src/runs.rs`: the run routes (`run_entries()`, `mount_runs`): start by hand, cancel, pause and resume, the run reads.
- `src/repair.rs`: `POST /runs/{run}:repair`: what may be repaired, with which version and as whom (a version runs only as the
  principal it was accepted from: `runs.first_run_as` keeps the first one). Locks the job, then the run. The pass itself is
  `outcome::reopen`: the set (`repair_set`), the run `queued` again and unplaced, the attempts due. Needs no loop of its own.
- `src/outcome.rs`: what one outcome writes under the run's lock, for the Executor and the Reaper: the retry, the
  attempts that became due (`due`, by `run_if` and the repair pass), the run's end. `cancel` is the cancel of a run and of
  a deleted job's runs. Generic over `scheduler::HeldTx`.
- `src/record.rs`: the module's audit records, each written in the transaction of the change it tells of; `By` is the
  caller of a request with what its record takes from it. A call that changes nothing leaves none.
- `src/metrics.rs`: what the module counts (the instruments are the telemetry crate's `JOBS_*`). A transaction
  that ends a run answers a `RunEnd`, and the caller that commits it counts it, never before the commit. `waiting` reads
  the waiting runs by reason; the loops set that gauge after each Reaper pass, in every copy.
- `src/fires.rs`: `GET /jobs/fires` (the coming fires of saved triggers, merged by time) and `GET /jobs/fires/preview`
  (an unsaved expression), both from `cron.rs`; `fire_entries()`, `mount_fires`. No job may be named `fires`.
- `src/api.rs`: the bodies `CreateJob`, `PatchJob`, `Job`, `JobPrincipal`, `JobVersion`, `RunBrief`, `RunJob`, `Run`, `Attempt`.
- `src/errors.rs`: the errors and small request checks every job route shares; `jobs.rs` re-exports them.
- `src/jobs.rs`: the job routes (`job_entries()`, `Jobs`, `mount_jobs`): create, list, read, `PATCH` (a new
  definition makes the next version and replaces the cron triggers), hard `DELETE` (`409` while a run is
  active, unless `cancel_runs=true`), versions; owner or
  `HoldsCheck` decides who sees and changes a job. `lib.rs` has the module's `entries()` and `mount`, for `platformd` to call; it calls neither yet.
- `tests/jobs.rs`: the job routes over HTTP on the test Postgres.
- `tests/trigger.rs`: the Trigger pass, queue, replace, missed fires, a broken trigger.
- `tests/dispatch.rs`: the Dispatch pass (two copies, the overlap hold, the cap, the bounds, placement, cancels).
- `tests/executor.rs`: renewal, the fence, retries, `lost`, cancels, two ends at once. `tests/common`: shared helpers.
- `tests/reaper.rs`: take-overs, the hold of a lost attempt's retry, a copy that dies while it confirms, cancels.
  `tests/common/run.rs`: one run with given tasks, shared with `tests/executor.rs`.
- `tests/sql_task.rs`: the SQL task against an engine in memory (the statement's text picks what it does).
- `tests/sql_task.rs` also has those live rows: what the executor writes and what the Sweeper ends.
- `tests/sweeper.rs`: the run timeout (what it ends, what it leaves alone, two copies) and the owed closes.
- `tests/repair.rs`: repairs over HTTP, their attempts claimed and ended as the loops do.
- `tests/loops.rs`: runs that go to their end with the loops alone, the slots, the stop, a held retry, a panic.
- `tests/journey.rs`: one test per journey step, `#[ignore = "journey step N: …"]` until it lands.
