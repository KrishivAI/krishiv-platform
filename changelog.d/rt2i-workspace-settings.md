- Changed: the compute pickers (the frame's picker, the SQL editor, notebooks and table samples) start on the
  workspace's `compute.default` until a person chooses a compute, and wait for that setting before picking one.
- Removed: the settings page no longer shows `statement.read_threshold_bytes`, which nothing reads yet, or
  `results.download_max_rows`, which is set through the API.
