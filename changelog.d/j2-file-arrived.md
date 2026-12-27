- Added: a `file_arrived` trigger starts a job when a file is written under a volume path, at most once in its
  `min_interval_seconds`, with an optional `glob`. Saving it and every start need `READ` on the volume. Nothing writes
  the `file.written` event yet, so no job starts this way for now. Outside locations cannot be watched yet.
- Upgrade: migration `jobs_file_arrived` adds `job_triggers.volume_ref` and `volume_prefix`. No action is needed.
