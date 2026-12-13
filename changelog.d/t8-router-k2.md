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
- Changed: a compute starts with a workload group file of its own, which follows its profile: `sql` computes get a separate
  group for small jobs. It sets no limit yet.
- Internal: the note adds a reason beside `pending` and a separate program certificate for setting limits on a running
  compute. `krishiv-launch` has a new call, `groups`.
