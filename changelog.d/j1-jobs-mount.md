- Added: the job, run and schedule routes (`/api/v1/w/{ws}/jobs`, `/runs`, `/jobs/fires`) are served, with their audit
  actions; a refused call names the job or run it asked for, and an allowed change that fails leaves one `failed` record. Nothing runs a job yet: a run stays `queued`, and the
  console does not show Jobs.
