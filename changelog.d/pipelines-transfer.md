- Added: `POST /api/v1/w/{ws}/pipelines/{pipeline}:transfer` gives a pipeline to another owner. It needs MANAGE on the
  workspace. A deployed pipeline starts no run until the new owner resumes it.
- Fixed: a pipeline that got a new owner because its owner was deactivated no longer runs with the new owner's rights
  before the new owner resumed it.
