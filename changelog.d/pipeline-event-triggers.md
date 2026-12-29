- Added: a pipeline can be triggered by a job that finished, by an updated table (`table.committed`) and by a file that
  arrived in a volume. A Delta table registered by location gets no table trigger.
- Upgrade: the migration adds the columns of the event triggers to the pipeline triggers; no action is needed.
