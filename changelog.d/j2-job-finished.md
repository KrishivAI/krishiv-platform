- Added: a `job_finished` trigger starts a job when a run of another job of the workspace ends in one of the states it
  names (`succeeded` by default). Runs carry the run ends they started for in `trigger_ref`. Nothing runs a job yet.
- Upgrade: migration `jobs_job_finished` adds `job_triggers.upstream_job_id`, `feed_position`, `feed_read_at` and
  `runs.trigger_ref`, with an index. No action is needed.
