- Added: `POST /api/v1/w/{ws}/pipelines/{pipeline}:transfer` gives a pipeline to another owner. It needs MANAGE on the
  workspace. A deployed pipeline starts no run until the new owner resumes it, and until then nobody else can deploy it.
  One that was never deployed waits for a deploy by its new owner. A transfer is refused while a run is open or its
  checks are still being measured, or while an earlier run may still write. Known limit: the
  platform cannot change the owner in the engine yet, so a pipeline that the engine already has under its former owner is refused every run with
  `KRISHIV_PIPELINE_OWNER_DIFFERS`, also after the new owner resumed it.
- Fixed: a pipeline that got a new owner because its owner was deactivated no longer runs with the new owner's rights
  before the new owner resumed it. A run that the owner before had started is stopped, and commits nothing more. The
  checks of a run that the owner before asked for are then not measured, with the reason `owner_changed`. A deploy that
  stopped half-way is then finished only by the new owner, and a deploy that is under way
  while the owner changes stops with `KRISHIV_PLAN_STALE`. Pipelines that a deactivation gave away before this
  upgrade wait for their owner once more, whether they were deployed or not: the owner resumes or deploys them.
  So do pipelines that may have come back to their creator after such a deactivation.
- Changed: a run, its checks and a deploy need an owner who is active in the workspace. A run whose owner is not any
  more is stopped, and commits nothing more.
- Changed: a run starts and goes on only while the owner of the pipeline may run statements on the compute it
  is for. Otherwise it fails with `KRISHIV_PIPELINE_OWNER_MAY_NOT_USE_COMPUTE`. Give the owner `RUN` on the compute, or choose another one.
- Changed: a pipeline with a dataset that runs Python or other user code is refused at the check and at the deploy, with
  `KRISHIV_PIPELINE_USER_CODE_UNSUPPORTED`, because a compute on one machine is not separated from the platform in 0.2.
  A deploy that stopped half-way is not finished for such a pipeline either.
  An engine that does not say whether a dataset runs user code is refused as before. Pipelines of plain SQL are not
  affected.
- Changed: a call to a compute's engine about a run is given up after at most 40 seconds. The run then waits with the
  reason `compute_unreachable` or `start_unconfirmed`, and the next step asks again.
