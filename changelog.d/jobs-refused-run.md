- Fixed: a job run whose run-as identity is refused its compute ends `failed` with `KRISHIV_JOB_RUN_AS_NOT_ALLOWED` instead
  of waiting for ever.
- Added: the jobs of a deactivated principal are paused, with an audit record and a `job.paused` event.
