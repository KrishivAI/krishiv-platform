- Changed: a run of a pipeline that is stopped before the engine was asked to start it starts nothing. When the engine
  was asked and gave no answer, the stop finds the run and ends it, or waits with `start_unconfirmed` until the
  compute is stopped.
- Changed: a stop on a compute that does not answer shows the wait reason `compute_unreachable`.
- Upgrade: the migration `20261229150200_pipeline_run_asked` adds two columns to `updates`. Nothing to do.
