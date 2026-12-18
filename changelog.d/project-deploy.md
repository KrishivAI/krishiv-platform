- Internal: `POST /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments`
  (`krishiv_platform_projects::routes::DEPLOY`) turns a stored plan into a deployment, once, only for who made it and
  only while the target and every object it changes are as the plan saw them (`409 KRISHIV_PROJECT_PLAN_GONE`,
  `KRISHIV_PROJECT_TARGET_MOVED`, `KRISHIV_PROJECT_OBJECT_MOVED`); answers `202` with the deployment, its rows in the
  apply loop's order, and replays under the same `Idempotency-Key`. Audit actions `project_deployment.create` and
  `project_deployment.lose_files` (a deployment whose files were taken to make room). The apply loop is not running
  yet, and the route is not mounted by `platformd serve` yet.
