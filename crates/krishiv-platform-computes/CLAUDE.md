# krishiv-platform-computes

Layer 3 module crate: the compute manager (`design/platform-specs/computes.md`, features C1, C2, C11). No edge to
another layer-3 crate. Tasks: CM-T1 (data model), CM-T2 (state machine, reconcile loop, adoption), later CM-T3 on
(backends, start and stop, tokens), CM-T6 (sizes, limits, defaults), CM-T7 (engine channels and pins), CM-T10
(billing rules, Usage feed); `ops/work-breakdown-input-platform-4.md`.

## Layout
- `src/member.rs`: member states and the transition function (spec §3). One member is one process lifetime:
  `stopped` and `failed` are final.
- `src/compute_state.rs`: the compute's (page state, router state) pair from its live members (§3.1, ten rows,
  first match wins), `DesiredState`, `StopReason`.
- `src/refusal.rs`: the `start_refusal` projection and the start gate (§3.1, §6.2), error classes.
- `src/adopt.rs`: what `platformd` does with each member row at start (§6.6).
- `src/sizes.rs`: the admin's size list from `platformd.toml` (validation, the shipped XS-XL default, removal of a
  used size) and the install's CPU and memory budget (§4, §8.2).
- `src/settings.rs`: profiles and their idle rules, the idle range, workspace idle defaults, `computes.limits`
  (§8.1, §8.2; the byte caps are refused until engine E6). Only `Limits::confirmed_by(limits_confirmed)` may reach a
  member: a limit stored by 0.1 waits for a `PATCH` that names it.
- `src/auto.rs` (T8 K2.4): `mode`, Auto's bounds, the pinned fields and Auto's own values (migration `20261214210000`), and
  the values in effect. Take an idle timeout or a `concurrency` that something acts on from `Auto::idle_timeout` and
  `Auto::limits`, never from the columns `idle_timeout` and `limits`. The loop that writes `auto_values` is not built.
- `src/stored_limits.rs`: the install-wide list of limits that wait so, which `platformd upgrade-check` prints.
- `src/resource_groups.rs`: the member's resource-group document from its profile and the limits in force (§8.1, §8.2);
  the memory limit is on every leaf, since the engine does not read it from a parent. A member starts
  with the document without limits (`platformd`'s `compute_specs.rs`).
- `src/engine.rs`: engine versions, `engine_setting` (channel, minor line, exact), resolution against the admin's
  and the organization's lists, and the compute a pin picks (§7.1).
- `src/billing.rs`: `start_kind` (§9's table with its two overrides, over `claims::StartCause`), `start_path`
  (`StartRoute`), `bill_reason`, the observed open and close times, and the Usage feed's per-size sums (the
  cloud's 60 s minimum) (§9). The pass writes a first interval with these rules; never keep a second copy.
- `src/catalog_settings.rs`: `catalog_settings`, the engine settings of one member's workspace catalogs (J6-E):
  one `iceberg-rest` catalog per live catalog, declared under its fold with the written name in the warehouse,
  `token = file:<member-token>`, `option.actAsUser`, `storage = allowed-prefixes` and the workspace's managed folder
  as `krishiv.io.local.allowedRoots`; names whose fold the engine cannot declare are `skipped`. Needs an engine with
  engine PR #1239.
- `src/registered_url.rs`: a `registered` compute's `url` and `flight_sql_url` checks and stored forms (§10).
- `backend` and `conformance`: re-exports of `krishiv-platform-compute-backend` (the interface, §5.1) and
  `krishiv-platform-compute-conformance` (the suite), their own crates so backend crates need no store (TA3.6).
  `adopt::ObjectSeen` lives in the interface crate and is re-exported here.
- `src/local.rs`: the `local` backend (§5.2), form without delegated cgroup or user range (compose form):
  member directory `<root>/<member>/` (`member.json` last, `identity/` 0600 by rename, `state.json` with pid +
  `/proc` start time), own process group, empty env but PATH/HOME, TERM then KILL, `ReadyProbe` trait for
  `/readyz` + identity report (given the expected member). Linux only. `tests/local.rs` runs both suites with a
  shell-script engine.
- `src/local/admin_probe.rs`: `AdminProbe`, the production `ReadyProbe` (admin.v1 `GetReadiness` + `GetVersion`
  over TLS, the server checked under `server_name(member)` = `m-<uuid>`; below revision 5 the verified name is the
  identity, §6.6's fifth reading). `tests/admin_probe.rs` (plain, against the engine-client fake); the TLS half is
  platformd's.
- `src/local/procfs.rs`: `/proc` reads (state and start ticks, `alive`/`still_running`, the boot id);
  `src/local/files.rs`: `write_replace`, `make_dir` and the JSON record fields; `src/local/records.rs`:
  `member.json` and `state.json` to and from JSON; `src/local/errors.rs`: the `BackendError` constructors
  (`unavailable`, `foreign`, `invalid`), `spawn_error`, `still_populated` and `also`.
- `src/local/cgroup.rs`: `local`'s delegated-cgroup form (`LocalConfig::cgroup`): `i-<install>/m-<member>` cgroup
  (the install level: a second install on the same subtree never sweeps ours) made at start with
  `memory.max`/`memory.swap.max 0`/`memory.oom.group 1`/`cpu.max`/`pids.max`/`cgroup.max.depth 16`, entered by a `/bin/sh` trampoline
  (writes its pid to `cgroup.procs`, then `exec`s the engine; no `pre_exec`), ended by `cgroup.kill`, removed
  before the directory on `delete`; adoption needs the pid in the cgroup (CS15). Its tests in `tests/local.rs`
  need env `KRISHIV_PLATFORM_TEST_CGROUP` (an owned cgroup v2 dir with memory+pids delegated), else they skip;
  with `CI` set they fail instead. CI and lanes run them under `.github/scripts/with-test-cgroup.sh` (a user
  service with `Delegate=yes`), e.g. `.github/scripts/with-test-cgroup.sh cargo nextest run
  -p krishiv-platform-computes --test local`.
- `src/local/users.rs`: `compute.local_users` (§6.8): the root-owned range file `/etc/krishiv/compute-users`
  resolved against `/etc/passwd`, its checks (uid 0, own uid, `sandbox.local_users` overlap, above `i32::MAX`)
  and `UserRange::pick`, the allocation order (a freed user to its compute's waiter first).
- `src/local/launch.rs` + `src/bin/krishiv-launch.rs`: the launch step as a single-threaded helper binary (no
  `pre_exec`: unsafe is forbidden): `run --uid <uid> [--cgroup-procs <p>] -- <engine> <args>` moves itself into
  the cgroup, refuses extra descriptors, re-reads the range files, needs a root-owned engine, then setgroups,
  setresgid/uid, clears ambient + capset zero, `no_new_privs`, reads them back, execs. Exit 126 = refused, 125 =
  move failed. `signal --uid --pid --ticks --signal TERM|HUP|KILL [--group]` (only while the start time matches)
  and `clean --uid [--dir]` (SIGSTOP then SIGKILL to every process of the user by a `/proc` walk, then
  empties the directory) run as the member's user. `LocalConfig::local_users` (`LocalUsers { launch, members }`)
  and `MemberSpec::run_as` (set by the pass from `local_uid`) route a member through it. Real change of user tested only by the
  ignored test `privileged_the_helper_runs_signals_and_cleans_as_a_real_user` (`--run-ignored only privileged`,
  env `KRISHIV_PLATFORM_TEST_LOCAL_USERS=<uid>`, needs the two capabilities; fails without the env). Refusal
  tests use the `REFUSING_HELPER` fixture, never the host's range. `read --uid --dir <events dir> [--segment
  <n> [--from] [--max]]` lists or streams the member's event segments as its user (`src/local/events.rs`).
  `key` and `groups --uid --dir` write the member's own `0600` files from stdin (`src/local/own_file.rs`, `OwnFile`):
  `key.pem` and `resource-groups.json`. A new one goes in `OwnFile::ALL`, or the half-object sweep's `rmdir` fails.
  `MemberSpec::resource_groups` is the group file's first value only; the engine replaces the file.
  `separates_customer_code` = `local_users` and `log_writer` both set and the unwalled set empty (members found at
  `new()` with no user, started without a writer, or with a `member.json` / `state.json` that does not read; each
  leaves the set at its delete or sweep).
- `src/local/events.rs`: a member with a user writes its event file in `<members>/<m>/events/ev.NNNNNN.jsonl`
  (args set by `platformd`, 16 MiB x 2; the spec's `krishiv.events.file.*` dropped) until engine need CM-E3;
  `LocalBackend::event_segments` / `read_events` read it through the helper (`O_NOFOLLOW` dir and segment,
  regular files only, at most 16 listed, `READ_MAX` 32 MiB a read). The collector that calls them is not built yet.
- `src/local/as_user.rs`: a member with a user: `<members>/<m>` (0700 + ACL user `rwx`, cwd and HOME) and
  `<members>/<m>.identity` (ACL user `r-x`, files 0644); signals via the helper (on a blocking thread; the
  startup sweep's alone waits inline); delete order = kill, cgroup, `clean --dir`, `rmdir`, identity dir, then the
  data dir. `<data dir>/<m>/user` (the uid, written by `create` before the user's directories) is what `delete`
  and the half-object sweep read when `member.json` is missing or does not read: a half object's user, or (with a
  `state.json` or a damaged `member.json`) the user to `clean` as once the directory's ACL still names it. Only `delete` makes that ACL
  check and runs `clean --dir`; the startup sweep (`sweep_half_objects` -> `remove_user_dirs_unrun`) removes a half
  object's directories only while its work directory is empty, else it keeps the object for an explicit `delete`. `src/local/acl.rs`: the `system.posix_acl_access`
  bytes (no libacl). `krishiv-platform-compute-backend`'s `src/tree.rs`: `remove_tree` (delete) and the helper's
  `empty`: any depth, a few descriptors and no names held (`rmdir` first, `openat` down only on `ENOTEMPTY`, the
  listing open while its entries go, `..` back, checked by inode). `delete_member`: a
  half object by id, before a member with no reference frees its user.
- `src/local/writer.rs` + `src/bin/krishiv-logwriter.rs` (`LocalConfig::log_writer`): `start` makes `<m>/logs/`
  (mkdir that fails when it exists), starts the writer (`krishiv_platform_logring::cli`) on one pipe, the member's
  stdout and stderr are its write end; writer pid + start ticks + the start's `boot_id` in `state.json`. In the
  cgroup form the writer runs in its own cgroup `<subtree>/i-<install>/w-<m>` (`memory.max` 16 MiB + its
  ring's two segments, swap 0, `oom.group`, `pids.max` 4, depth 0). `delete` gives it 5 s to drain, then `cgroup.kill` (cgroup form) or KILL,
  and removes `w-<m>`; the start sweep removes a `w-` cgroup whose member directory is gone.
  A writer gone while its member lives ends the member (`end_if_writer_gone`, decided once into `state.json`'s
  `writer_lost`); the pass records `failed`/`log_writer_lost` and `compute.log_writer_lost`, also while draining.

- `src/claims.rs`: the reconcile loop's store (§6.1) over `compute_claims` (migration `20261130210000`, with the asked `start_cause`): `claim`
  (scan with no holder set, claim under the compute's settings, epoch + 1), `fence` (locks the claim row, checks
  holder and epoch, renews the lease), `Fenced` (`snapshot`: compute + live members + members ended within 10 min;
  `insert_member`, `update_member`, intervals, events, `stop_compute`, `commit`/`finish`, which publish the router rows),
  `StartCause`. Every write of a pass goes through a `Fenced`; never open another transaction for them. Its
  `.cross_organization()` call is a line of the store's `tests/call_sites.rs`; the loop's grants are lines of the
  testkit's `XORG_GRANTS`. Times are whole microseconds. `tests/claims.rs` needs the test Postgres.
- `src/reconcile.rs`: the pass's plan (§6.1 step 2, §6.2, §6.3, §6.5), pure: `plan(snapshot, now, policy)` →
  `Insert` (asked cause, else `start`, else a crash restart with backoff 1/10/60 s), `Launch`, `Observe`,
  `TimeOut` (120 s), `Stop { drain }`, `CrashLoop` (3 trailing crash restarts); `next_due` 1 s while a member
  moves, else the 10 s timer. `compute_claims.start_cause` is the asked cause; `insert_member` clears it.
- `src/pass.rs`: the executor (§6.1): `Executor { store, holder, backend, specs, clock, policy }::run`
  claims one due compute, snapshots and plans in one fence (`ClearAsked` runs there), then runs each action with
  no transaction open during a backend call (`guarded`: the lease is renewed every `TIMER`; a refused fence =
  `Outcome::Lost`, write nothing more), each write in its own fence, then `finish(next_due)`. `Specs` resolves the
  `MemberSpec` and the refusal causes outside the compute row. A member that ends makes the compute due at once.
  A drain never holds the claim for the grace: `ComputeBackend::signal_stop` delivers the graceful stop and
  answers without waiting (`local`: `SIGTERM`), recorded once as `state_reason = stop_sent` (`Fenced::note_drain`,
  `updated_at` kept as the drain's start); later passes observe on the timer (or the grace's end) and kill with
  `stop(r, 0)` at the grace's end (a refused kill: `kill_refused` + one `MemberStopRefused` event); draining
  members' steps run after the others (a `:start` is not held). The grace is `Policy::drain_grace`.
  `last_seen_at` moves on every observation that saw the member alive (`Fenced::seen`, no router version); a crash
  closes its interval at `last_seen_at`; a crash's event is `MemberCrashed` with the exit status.
  `start_kind(cause, ended_stop)` is §9's table; the pass passes `None` until the start path records the ended
  stop (Kueue's `Quota`/`QueueEviction`, Kubernetes only). `tests/pass.rs` drives it with a scripted backend.
  §6.8 renewals beside an `Observe` of a member with an object: `RenewToken` (no `token_minted_at`, or 5 min old;
  `Specs::member_token` -> `renew_token` -> `Fenced::token_renewed`) and, for `running`/`draining` only,
  `RenewTrust` (`Specs::trust_version`, cheap, every pass; on a difference from `compute_members.trust_version`
  `Specs::member_trust` -> `update_trust` -> `Fenced::trust_renewed`, which stamps the written material's version
  and the token's mint time). The launch stamps the spec's own version, so a new member gets no reload. Both
  stamps are own-statement writes, never `update_member` (the pass's later writes come from an older row).
- `src/serve.rs`: the loop driver (§6.1): `Executor::serve(shutdown, on_pass)` runs passes until `Idle` (or an
  error), then waits for `LISTEN` on `claims::CHANNEL` (the store's `listen::Wakes`) or `Policy::timer`
  (default `TIMER`; due times and the lease renewal stay on `TIMER`); shutdown is
  looked at between passes and in the wait, never inside a pass.
- `src/start.rs`: the start and stop paths (§6.2, §6.3): `ask_start(store, key, AskedStart, Outside)` and
  `ask_stop` (a person's), one workspace transaction each, **claim row locked first**, then the `computes` row.
  The start gate runs on the causes read there (`Outside` brings the admin run state, the certificate and the
  operations workspace); a refusal writes nothing. On a compute already `running` a passed start only leaves its
  cause + wake (`Asked::CauseLeft`); `ask_stop` leaves a `CertificateUnavailable` stop alone while the certificate
  is not issued (that reason is the cause). Both make the compute due at once (no holder:
  `least(due_at, now())`; a held claim: `greatest(now(), due_at + 1 µs)`, so `finish` keeps it) and notify
  `claims::CHANNEL` with the compute id. `tests/start.rs` needs the test Postgres.
- `src/admission.rs`: `[admission]` of `platformd.toml` (the queue's bounds and waits, their ranges); the route states
  carry it (`ComputeRules::admission`, `StatementApi::admission`, `WakeApi::admission`) into `start::start_in`.
- `src/start_queue.rs` (K2.2): the typed calls of the `compute_start_*` definer functions (migration
  `20261213225000`), which hold all the rules: one entry per compute, bounds, displacement, turns, the fair order
  (class, then round robin over organizations, then workspaces). Both tables are install-wide with no grant to any
  role. `tests/start_queue.rs` needs the test Postgres. The pass inserts a member only with a slot
  (`Fenced::take_slot`, restore class, for a compute that should run) and gives it back in the write that records how
  the start ended (`Fenced::release_slot`); after that commit `Executor::wake_next` makes
  the next computes due. `compute_claims.start_turn` (migration `20261214093000`) says that there may be an entry, so
  only such a pass takes the admission row.
  Metrics: the pass counts a wait after the commit that gave the slot (`Fenced::waited`), each route a refusal
  (`Full::count`) in its state's `metrics`, which `serve` sets to its one registry; `/metrics` reads `start_queue::counts`.
  **A start of a stopped compute waits with `desired_state = stopped`** (`start::queue_start`; `Snapshot::waits`: an
  asked cause and a `start_turn`); `Fenced::admit_asked` makes it `running` in the write that gets the slot. A turn that
  ends with no slot ends its `:start` (`Executor::turn_over`, or `queue_start` when a new request came first) with
  `KRISHIV_COMPUTE_START_QUEUE_TIMEOUT` or `..._FULL`, and a statement that waited on it ends with the same class
  (`statements::NotRun`; `compute_claims.start_ended_as` keeps why until the next start is asked). A caller of `start_in` that gets `Asked::Queued { displaced: true }`
  calls `start::wake_displaced` after its commit (a failure there is logged: the start stands).
  While it waits, the `:start` operation's `progress` is `operations::queued`; the pass clears it once the compute has its
  slot (`operations::admitted`), in a workspace transaction, since the loop's role does not write `operations`.
- `src/router_table.rs`: the router's rows (`router.md` §3.1, §4.2; migration `20261203030000`): `publish(tx, key)`
  derives a compute's two names from its row and live members and writes only changed rows, one version each, with
  a `router_changes` row. Called last in every `Fenced::commit` that moved state, every `finish`, `ask_start` and
  `ask_stop`; a new writer of what the router reads locks the claim row first and calls it. Names carry no domain.
  `tests/router_table.rs` needs the test Postgres.
- `src/router_stream.rs`: the router's stream (`router.md` §4.1): `ROUTER_TABLE` (program-internal, `krishiv-router`
  only) answers JSON lines, always a snapshot first, then changes one version a line, heartbeat every 5 s; a gap ends
  it. `Relay` is one per process (`close()` at shutdown, or a graceful shutdown waits for the streams);
  `ChangesRemoval` (`computes.router_changes`) keeps `router_changes` an hour. `platformd` mounts and registers
  both when its composition exists. `tests/router_stream.rs` needs the test Postgres.
- `src/statements.rs`: the temporary statement routes' row (§10, HQ1-1) over `console_statements`: `insert`
  (idempotency key per owner), `submitting` (member written once), `submitted`, `finish`, `not_run`,
  `row_too_large`, `page_read`, `start_for_statement` and the read-only `waiting_for_start`, and the
  `StatementHousekeeping` work with its `Reattach`. `tests/statements.rs` needs the test Postgres.
- `src/statement_history.rs` (J6-D): `record_ends`, called in every end's transaction (`finish`, `end_pending`,
  the housekeeping step), writes the query's platform end (`query_live` `ended` seq 0 + `query_history`
  `ended_by = platform`, key compute/session/operation id) for a final row with a member; `ON CONFLICT DO
  NOTHING` on the live row makes it once and leaves a key the collector holds alone. The housekeeping passes each
  end's class (`Ends::Classed`): its role may not read `error_class`.
- `src/statement_api/`: the routes (run, state, result page, cancel) on `krishiv-platform-api`'s frame:
  `mod.rs` entries, `StatementAccess` (`RUN`, name key, outside causes; `platformd` implements it) and `mount`;
  `engine.rs` the `StatementEngine` trait (submit, progress, page, cancel on one member; `connect.rs`
  is it over Spark Connect, every session read-only: its refusal is `READ_ONLY` in the platform's words, an engine
  that does not confirm it `ENGINE_NOT_READ_ONLY`, never a writable session instead; result pages by `ReattachExecute` after a `<skip>.<response id>` cursor; `rows.rs` an engine
  Arrow IPC batch as the page's columns and JSON rows, each with its JSON size, typed by `ResultTypes` (the
  result's Spark schema, read by the first page and kept in `console_statements.result_types`); a type it does not
  show is `PageRead::NotShown`, `422 KRISHIV_STATEMENT_TYPE_NOT_SHOWN`); `housekeeping.rs` the housekeeping's `Reattach` over it; `run.rs` the run route and its detached submit task (waits for a start, `NOT_RUN` before the
  window's edge); `read.rs` the owner's routes and `follow`; `wire.rs` the bodies (the console stub's names).
  `tests/statement_api.rs` drives them through the frame with a scripted engine.
- `src/wake_route.rs`: the router's `POST /internal/v1/computes/{compute}:wake` (router.md §5.1, RT-T2): the name
  check (`name_names`: workspace label, or the organization's host label in the cloud), the outside causes read
  first, then one transaction under the claim row lock: guard 2's counts over `compute_wakes` (20 per compute per
  hour, 3 per source per 10 min), a `started` row younger than 30 s is the same wake, the start in a savepoint and
  its `compute.start` record. `WakeApi` keeps each compute's last `202` or per-compute `429` in memory (never a
  `409`: a refusal runs the gate again, §5.1; never a per-source `429`), and repeats a `202` only while its start stands
  (`start_queue::waits`, or the compute should run);
  `WakeHousekeeping` (`computes.wakes`) removes rows past the hour. `tests/wake_route.rs` needs the test Postgres.
