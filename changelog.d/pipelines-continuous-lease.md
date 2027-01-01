- Upgrade: the migration `20261229150500_pipeline_leases` adds the table `pipeline_leases` and two columns to
  `pipelines`. Nothing to do. After a restore from a backup, pipelines start no run while `pipelines.writer_unproven`
  is set, because runs that the backup does not know of may still write. To clear it, use `krishiv-host restore start-pipelines`.
- Internal: a supervisor carries on the runs of continuous pipelines. One process at a time holds a pipeline's lease; a
  run that ends is started again after a wait that doubles up to 5 minutes, and after 10 restarts in one hour the
  pipeline waits until a person starts it. The `warn` checks of a run that ended are measured before the next one
  starts, for at most 2 minutes. No pipeline can be set to run continuously yet.
