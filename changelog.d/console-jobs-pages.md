- Added: console, Jobs (`/w/{ws}/jobs`): the jobs you can see with their last 10 runs as a strip, the last run, the
  next run and the owner, and a "Last run failed" filter kept in the address.
- Added: console, Job (`/w/{ws}/jobs/{job}`): the job's last run, schedule, run-as and version, Run now (it
  asks for the values of the job's parameters, if it has any), Pause and Resume, and tabs Runs, Tasks and
  Settings (the triggers, the versions, and the definition as code with Copy and Download).
- Added: console, New job and Edit: SQL tasks with their order, parameters, retries, timeouts and cron
  schedules with the next five runs; Edit keeps what you typed when someone saved in between.
- Added: console, Run (`/w/{ws}/jobs/{job}/runs/{run}`): what failed first, each task's attempts and their queries, and
  Cancel.
- Added: console, Schedule (`/w/{ws}/jobs/schedule`): the next 7 days of scheduled runs in your time zone, with paused
  jobs greyed and the days on which the clocks change marked.
- Added: console, Compare runs (`/w/{ws}/jobs/{job}/compare`, opened from a run): what differs between two runs of a
  job in one sentence, the runs and their tasks side by side, and the changed lines of the definition.
- Added: console, Projects (`/w/{ws}/projects`): what each project deployed to each target, its deployments, and one
  deployment's resources with what failed first and its files to download. A job that a project deploys says so, and its
  Edit page is read-only.
