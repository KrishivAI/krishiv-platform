- Added: the job, run and schedule routes (`/api/v1/w/{ws}/jobs`, `/runs`, `/jobs/fires`) are served, with their audit
  actions; a refused call names the job or run it asked for. Nothing runs a job yet: a run stays `queued`, and the
  console does not show Jobs.
