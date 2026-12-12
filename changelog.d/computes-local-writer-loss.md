- Added: a `local` member's log writer gone before its pipes closed ends the member as `failed` with
  `log_writer_lost` and a `compute.log_writer_lost` event (the writer's exit status when this `platformd` reaped
  it); a dead member counts so only when the two could not have ended together (seen alive by this `platformd`,
  or the cgroup form on the same boot). It is started again at once as a `crash_restart`, outside the crash count,
  under its own bound of 3 in 10 minutes, past which the compute stops with `CrashLoop` naming the writer.
  `krishiv-platform-logring` gains `reader::live_end`.
