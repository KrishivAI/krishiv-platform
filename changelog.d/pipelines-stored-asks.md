- Changed: every start of a pipeline run is stored before the engine is asked, with a number that only grows. A run
  commits its results only with the newest number, so of two starts of one run at most one can commit.
- Changed: when the engine gives no answer to a start, the platform looks for the run and takes it over. It asks again
  only when the compute that was asked has stopped. After 5 starts without an answer the run waits with
  `start_unanswered`; after 10 refusals in a row, with `start_refused`. Cancel such a run and start another.
- Changed: a run of a compute that is not ready waits with `engine_not_ready` and is asked for again after a while.
- Upgrade: the migration `20261229100000_pipeline_asks` adds the table `update_asks` and columns to `pipelines` and
  `updates`. Nothing to do.
