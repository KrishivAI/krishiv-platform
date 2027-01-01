- Added: a job can have a `run_job` task, which starts a run of another job and waits for it. The task succeeds when
  that run does, and cancelling or timing out the task cancels that run. Runs nest at most 10 deep.
