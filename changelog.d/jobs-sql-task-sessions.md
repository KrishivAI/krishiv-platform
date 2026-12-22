- Added: the engine sessions of a job's SQL task. The platform sends each statement at most once and says when its outcome
  is not known; the catalog serves a running task's statements with the grants of the job's run-as principal. A repair
  is refused while an earlier session is not confirmed closed, unless `accept_unfinished` is set. Not served yet.
