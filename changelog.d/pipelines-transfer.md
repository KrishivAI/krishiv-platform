- Added: `POST /api/v1/w/{ws}/pipelines/{pipeline}:transfer` gives a pipeline to another owner. It needs MANAGE on the
  workspace. A deployed pipeline starts no run until the new owner resumes it. One that was not deployed yet waits in the
  same way after its first deploy, unless the new owner deploys it. Known limit: the platform cannot change the owner in
  the engine yet, so a pipeline that the engine already has under its former owner is refused every run with
  `KRISHIV_PIPELINE_OWNER_DIFFERS`, also after the new owner resumed it.
- Fixed: a pipeline that got a new owner because its owner was deactivated no longer runs with the new owner's rights
  before the new owner resumed it. The checks of a run that the owner before asked for are then not measured, with the
  reason `owner_changed`.
- Changed: a pipeline with a dataset that runs Python or other user code is refused at the check and at the deploy, with
  `KRISHIV_PIPELINE_USER_CODE_UNSUPPORTED`, because a compute on one machine is not separated from the platform in 0.2.
  An engine that does not say whether a dataset runs user code is refused as before. Pipelines of plain SQL are not
  affected.
