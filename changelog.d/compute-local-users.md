- Added: `compute.local_users` for the `local` compute backend (in progress): the root-owned range file
  `/etc/krishiv/compute-users`, a user of the range per member allocated in the start (a freed user goes to its
  compute's waiting member first, a timed-out wait is not a crash; a wake or statement within 60 s of the compute's newest member's
  timed-out wait fails at once, so an explicit `:start` that makes a newer member ends that refusal early), and the `krishiv-launch` helper that runs a member as its user with no capabilities left
  (`LocalConfig::local_users`, `MemberSpec::run_as`). Each such member has its own directory (its working and home
  directory, readable only by its user and `platformd`) and an identity directory its user can only read; `delete`
  ends the user's processes, empties the directory as the user and removes both, at any depth. A member whose
  `create` failed has its directories removed by its id (`ComputeBackend::delete_member`, new) before its user
  is freed. The helper's `signal` and `clean` change only the effective uid, so the member's code cannot signal
  them, and send every signal through a pidfd; a `stop` whose graceful stop cannot be sent is the hard stop at
  once. An existing members' root is refused unless `platformd`'s user owns it and no one else may write
  to it. The backend still declares
  `separates_customer_code = false` until members' logs can be read through the helper.
- Added: `LocalConfig::log_writer`: a `local` member's stdout and stderr go through one pipe to its own
  `krishiv-logwriter`, which keeps them in a ring of two 16 MiB segments in `logs/` (at most 32 MiB plus two lines
  on disk whatever the member prints); the member holds no descriptor of a file. Where cgroups are delegated the
  writer runs in its own cgroup (about 48 MiB of memory: 16 MiB plus its whole ring, whose pages are charged to
  it; 4 processes) and is ended with it at `delete`. The writer's loss is not yet detected.
