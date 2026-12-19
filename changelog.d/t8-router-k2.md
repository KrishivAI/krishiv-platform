- Internal: design note for platform 0.2 topic T8 (router), second PR: compute limits whose enforcement the API states
  (a new limit the engine cannot enforce yet is refused; a limit stored by 0.1, which had no effect, is announced
  before it applies), adaptive admission for compute starts and wakes with one queue entry per compute, priority
  classes, deadlines and a fair share per organisation and workspace that holds across replicas (entries are locked
  only under the install's admission row, only waiting ones count in the queue bounds, and a request that finds a
  dead entry starts a new turn on it), idle that counts every
  query as work except a closed list of metadata calls, and the first part of Auto mode for computes created at 0.2
  (existing computes stay fixed).
- Added: a compute's `limits` take `max_queued`, the queries that may wait for a slot (0: none waits); `max_queued_time_s` is
  refused until the engine can enforce it. The compute answer's new `enforcement` says per limit whether it is in
  force. For now every limit answers `pending`: it is stored and not yet sent to the engine, as in 0.1.
  On a `registered` compute it answers `not_applicable`, since the platform does not configure that server, and
  `max_queued` is refused there.
- Internal: the row of a compute records which limits were set or confirmed since 0.1 (`limits_confirmed`), so that a limit
  stored by 0.1 does not begin to apply at the upgrade. A change that names a limit confirms it, also with the same value.
- Changed: a compute starts with a workload group file of its own, which follows its profile: `sql` computes get a separate
  group for small jobs. It sets no limit yet: a stored limit answers `pending` and is not enforced on any backend, since
  nothing writes the stored limits into a running member's file yet. The `kubernetes` backend does not give a member that
  file at all, and it logs a warning when it makes a member from a spec with groups.
- Internal: `krishiv-launch` has a new call, `groups`; the `docker` backend mounts the group file's directory writable.
- Added: `platformd upgrade-check` lists the computes with limits that 0.1 stored and no admin has confirmed. It only
  reads, and answers the same before and after `platformd migrate`.
- Upgrade: a migration adds `computes.limits_confirmed`; nothing to do before or after it. A limit that 0.1 stored on a
  compute had no effect there and does not begin to apply at the upgrade: it waits until an admin confirms it.
  `platformd upgrade-check` lists those limits (in the compose install:
  `docker compose exec platformd platformd upgrade-check`). To confirm one, send a `PATCH` of the compute that names it
  in `limits`, also with the same value; `null` removes it. Before a step back to 0.1, remove `max_queued` from every
  compute: 0.1 does not know the field, and one compute that has it fails the list of its workspace.
- Internal: the tables and functions of the queue of compute starts: one entry per compute, at most a set number of starts
  at once for the install, turns shared equally by organization and then by workspace.
- Changed: only a limited number of computes of an install start at once, 4 at first. The start of a further one, a restart after a crash among
  them, waits for its turn, and begins when an earlier start has ended. A compute that runs takes no turn.
  A restart or a resize of a running compute waits for its turn first: the compute serves until then.
  A compute whose start waits shows as starting. The router's wake call answers `queued` while it waits, and
  the operation of a `:start` has `progress` with `state: "queued"`, `queued_since` and `class` until then. A start that got no turn within 5 minutes ends with
  `KRISHIV_COMPUTE_START_QUEUE_TIMEOUT`. At most 32 starts of a workspace and 256 of the install wait: a further one
  answers `429 KRISHIV_COMPUTE_START_QUEUE_FULL` with `Retry-After` and a `reason` (`over_share` or `degraded`), or
  takes the place of a start of the workspace or organization that has more than its part of a full queue.
- Upgrade: migrations add `compute_admission`, `compute_start_queue`, `compute_claims.start_turn`,
  `compute_claims.queued_cause`, `compute_claims.operation_deadline` and `compute_claims.start_ended_as`; nothing to do
  before or after them.
- Added: the limit on computes that start at once follows how long starts take. It grows by one after as many fast starts as it
  allows at once, and is halved when two computes, each started beside another one, took longer than their target or ran into the start
  timeout within 10 minutes; 10 minutes
  after the last slow start it is back at its initial value. `[admission]` of `platformd.toml` sets `start_slots_min` (1),
  `start_slots_initial` (4), `start_slots_max` (32) and `start_latency_target_s` (`{ single = 30 }`). A client that connects to
  a stopped compute waits for a turn for 100 seconds less that target, and at least 30 seconds. With several
  `platformd` processes, the bounds of the one started last apply.
- Upgrade: migrations add the columns of the limit to `compute_admission` and `compute_start_queue.shared`; nothing to do before or after it.
- Added: `platformd serve` reads a settings file, `platformd.toml`, from the path in `KRISHIV_PLATFORMD_CONFIG` (optional;
  without it every setting has its default). Its section `[admission]` sets how many starts wait and for how long: `queue_max`
  (256), `queue_max_per_workspace` (32), `queue_max_per_org` (none), `queue_max_wait_s` (300) and `queue_park_s` (60).
  A file that cannot be read, a key it does not know or a value out of range stops the start.
- Fixed: a client that comes back to its place in the queue of starts is not counted as a new wake, so it is not refused
  while it waits; two `:start` calls on one operation wait as long as the later one.
- Added: `GET /metrics` of `platformd` shows the queue of compute starts: `krishiv_platform_admission_start_slots` and
  `krishiv_platform_admission_starts_queued` (gauges for the whole install, the same from every process),
  `krishiv_platform_admission_wait_seconds` by `class`, and `krishiv_platform_admission_refused_total` by `class` and `reason`.
- Added: a compute has a `mode`. A new one is `auto` unless the request says `fixed`: Auto will be able to move its
  `idle_timeout` and its `limits.concurrency`, within the bounds in `auto`. It never moves a field that a create or a change
  named; the answer lists those in `pinned`, and a change that leaves one out of `pinned` gives it free. `effective` has
  the values in effect. Nothing moves a value yet, so for now only the bounds have an effect. A `registered` compute is `fixed`.
- Upgrade: a migration adds `mode`, `auto_bounds`, `pinned` and `auto_values` to `computes`; nothing to do before or after it.
  Computes that exist stay `fixed`, with both fields pinned.
