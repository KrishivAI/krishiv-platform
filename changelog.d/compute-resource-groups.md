- Added: the members of a `local` or `docker` compute run under the compute's resource-group document: a `root`
  group with the compute's stored limits and a default leaf `root.queries` (plus `root.small_jobs` on `sql`
  computes), with each agent's own groups merged in. The reconcile loop writes it to every running member, again
  after a member is replaced and whenever the limits change; a `kubernetes` compute's members do not take it yet.
- Changed: `concurrency`, `memory_per_query_bytes` and `max_queued` of a `local` or `docker` compute now read
  `locked` in `enforcement` once every running member holds a group document (`time_limit_seconds` too, where
  every member's engine takes it); a pass that cannot write the document is counted in
  `krishiv_platform_compute_group_errors_total`. From then Auto's `concurrency` is in force by
  itself: with `concurrency_max` set and no concurrency named by a person, the first value Auto applies is
  `concurrency_max`; otherwise it is the first decision's value (a full queue raises the stored concurrency by its
  step, for example 4 to 6, cause `queue_wait`).
- Upgrade: migration `20261222120000_compute_member_groups` adds `compute_members.groups_version`; existing running
  members get the group document on the first reconcile pass after the upgrade.
