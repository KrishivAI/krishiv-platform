- Added: a job pauses itself after 5 scheduled runs in a row have failed, with an audit record and a `job.paused` event.
  `pause_after_failures` in the job's definition sets another number, at most 100; 0 turns it off.
- Upgrade: the migration adds `jobs.resumed_at` and an index on `runs`. No action is needed.
